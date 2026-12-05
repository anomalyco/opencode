export * as SessionContextUsage from "./context-usage.js"

import { ReasoningEfforts, type ContentPart, type Message } from "@opencode/ai/effect"
import { and, asc, desc, eq, gte, inArray, lt, sql } from "drizzle-orm"
import { Effect, Option, Schema } from "effect"
import type { Entry } from "@opencode/schema/config"
import { Provider } from "@opencode/schema/provider"
import type {
  Bucket,
  BucketID,
  BucketItem,
  BucketMeta,
  Cache,
  Info,
  Measurement,
  Media,
  MediaDim,
  Prompt,
  PromptPart,
  Reconcile,
  Step,
} from "@opencode/schema/session-context-usage"
import { SessionLegacy } from "@opencode/schema/session-legacy"
import { isRecord } from "@opencode/util/record"
import { CodeModeCatalog } from "../codemode/catalog.js"
import { CodeModeInstructions } from "../codemode/instructions.js"
import { Config } from "../config.js"
import { Database } from "../database/database.js"
import { Instructions } from "../instructions/index.js"
import { Location } from "../location.js"
import { Model } from "../model.js"
import { McpTool } from "../tool/mcp.js"
import { SessionCompactionBackground } from "./compaction-background.js"
import { SessionCompactionSubagents } from "./compaction-subagents.js"
import { SessionCompaction } from "./compaction.js"
import { SessionContext } from "./context.js"
import { SessionErrors } from "./error.js"
import { SessionHistory } from "./history.js"
import { SessionMessage } from "./message.js"
import { SessionRecentText } from "./recent-text.js"
import type { SessionSchema } from "./schema.js"
import {
  BlobRefTable,
  BlobTable,
  InstructionBlobTable,
  InstructionStateTable,
  SessionMessageTable,
  SessionPartTable,
  SessionTable,
} from "./sql.js"
import { SessionStored } from "./stored.js"
import { SessionSystemPrompt } from "./system-prompt.js"

type DatabaseService = Database.Interface["db"]

type Input = {
  readonly sessionID: SessionSchema.ID
  readonly topItems?: number
  readonly includeText?: boolean
}

type PendingEntry = {
  readonly gid: string
  readonly cat: BucketID
  readonly label: string
  readonly detail: string
  readonly chars: number
  readonly est: number
  readonly isCm?: boolean
  readonly detailFixed?: boolean
}

type MergedItem = {
  readonly id: string
  readonly cat: BucketID
  readonly label: string
  detail: string
  readonly detailFixed: boolean
  tokens: number
  inTok: number
  outTok: number
  readonly step: number
}

type MutableBucket = {
  est: number
  count: number
  provTok: number
  deltaTok: number
  estOnlyTok: number
  items: BucketItem[]
}

type LastUsage = {
  readonly prompt: number
  readonly input: number
  readonly cacheRead: number
  readonly cacheWrite: number
  readonly output: number
  readonly reasoning: number
  readonly model?: Model.Ref
}

type CachedUsage = {
  readonly sessionID: SessionSchema.ID
  readonly throughSeq: number
  readonly compacted: boolean
  readonly compactionCount: number
  readonly lastUsage?: LastUsage
  readonly sessionModel?: Model.Ref
  readonly cache: Cache
  readonly reconcile: Reconcile
  readonly reasoningNativeBytes: number
  readonly reasoningDroppedOnTurn: boolean
  readonly media: Media
  readonly buckets: ReadonlyArray<Bucket>
  readonly steps: ReadonlyArray<Step>
}

const DEFAULT_TOP_ITEMS = 12
const MAX_TOP_ITEMS = 50
const MAX_STEPS = 160
const MAX_MEDIA_DIMS = 64
const MAX_CACHE_ENTRIES = 64
const BLOB_BATCH_SIZE = 500
const BUN_FILE_RE = /Bun\.(file|write|Glob)/

const NATIVE_IMAGE_TOKENS = 1_500
const NATIVE_PDF_TOKENS = 2_000
const BACKGROUND_RESULT_KIND_RE = /<background-result\b[^>]*\bkind="([^"]+)"/
const BACKGROUND_RESULT_CMD_RE = /<background-result\b[^>]*\bcommand="([^"]+)"/
const EFFORT_VARIANTS = new Set<string>(ReasoningEfforts)

const BUCKET_ORDER: ReadonlyArray<BucketID> = [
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
]

const SETUP_BUCKETS = new Set<BucketID>(["skills", "cm_catalog", "mcp", "agents_local", "agents_global", "baseline"])

const FILE_INNER_TOOLS = new Set(["read", "edit", "write", "grep", "glob", "ls"])
const FILE_DIRECT_TOOLS = new Set(["read", "edit", "write", "grep", "glob", "ls", "list"])
const SHELL_TOOLS = new Set(["shell", "bash"])

const decodeCodeModeSummary = Schema.decodeUnknownOption(CodeModeCatalog.Summary)
const decodeCompactionCompleted = Schema.decodeUnknownOption(SessionMessage.CompactionCompleted)
const decodeNativeWindow = Schema.decodeUnknownOption(SessionHistory.NativeWindow)
const decodeMessageOption = Schema.decodeUnknownOption(SessionMessage.Info)
const decodeStoredUserOption = Schema.decodeUnknownOption(SessionStored.User)
const isSessionMessageID = Schema.is(SessionMessage.ID)
const isMediaRef = Schema.is(SessionStored.Ref)

const cacheByDb = new WeakMap<DatabaseService, Map<string, CachedUsage>>()

export const get = Effect.fn("SessionContextUsage.get")(function* (
  input: Input,
): Effect.fn.Return<Info, SessionErrors.NotFoundError, Database.Service> {
  const database = yield* Database.Service
  const db = database.db
  const topItems = clampTopItems(input.topItems)

  const header = yield* db
    .select({
      id: SessionTable.id,
      directory: SessionTable.directory,
      workspaceID: SessionTable.workspace_id,
      model: SessionTable.model,
      tokensInput: SessionTable.tokens_input,
      tokensOutput: SessionTable.tokens_output,
      tokensReasoning: SessionTable.tokens_reasoning,
      tokensCacheRead: SessionTable.tokens_cache_read,
      tokensCacheWrite: SessionTable.tokens_cache_write,
      maxSeq: sql<number | null>`(SELECT max(seq) FROM ${SessionMessageTable} WHERE session_id = ${input.sessionID})`,
      msgCount: sql<number>`(SELECT count(*) FROM ${SessionMessageTable} WHERE session_id = ${input.sessionID})`,
      measuredSeq: sql<
        number | null
      >`(SELECT max(seq) FROM ${SessionMessageTable} WHERE session_id = ${input.sessionID} AND type = 'assistant' AND json_extract(data, '$.tokens.input') IS NOT NULL)`,
      compactSeq: sql<
        number | null
      >`(SELECT max(seq) FROM ${SessionMessageTable} WHERE session_id = ${input.sessionID} AND type = 'compaction' AND json_extract(data, '$.status') = 'completed')`,
      instThroughSeq: sql<
        number | null
      >`(SELECT through_seq FROM ${InstructionStateTable} WHERE session_id = ${input.sessionID})`,
    })
    .from(SessionTable)
    .where(eq(SessionTable.id, input.sessionID))
    .get()
    .pipe(Effect.orDie)

  if (!header) return yield* new SessionErrors.NotFoundError({ sessionID: input.sessionID })

  const throughSeq = nonNegInt(header.maxSeq)
  // Key includes completed-step markers so polls during streaming hit cache while completed tokens invalidate it.
  const cacheKey = [
    input.sessionID,
    throughSeq,
    header.msgCount,
    header.measuredSeq ?? -1,
    header.compactSeq ?? -1,
    header.tokensInput,
    header.tokensOutput,
    header.tokensReasoning,
    header.tokensCacheRead,
    header.tokensCacheWrite,
    header.instThroughSeq ?? -1,
  ].join(":")

  const lru = getCache(db)
  const hit = lru.get(cacheKey)
  const cached = hit ? touchCache(lru, cacheKey, hit) : yield* compute(db, input.sessionID, throughSeq, header.model)
  if (!hit) putCache(lru, cacheKey, cached)

  const modelRef = cached.lastUsage?.model ?? cached.sessionModel
  const [windowLimits, prompt] = yield* Effect.all(
    [
      resolveWindowLimits(modelRef),
      resolvePrompt(
        db,
        input.sessionID,
        { directory: header.directory, workspaceID: header.workspaceID ?? undefined },
        input.includeText === true,
      ),
    ],
    { concurrency: "unbounded" },
  )

  return {
    sessionID: cached.sessionID,
    throughSeq: cached.throughSeq,
    compacted: cached.compacted,
    compactionCount: cached.compactionCount,
    window: {
      measured: cached.lastUsage?.prompt ?? 0,
      ...(windowLimits.limit === undefined ? {} : { limit: windowLimits.limit }),
      ...(windowLimits.compactionTrigger === undefined ? {} : { compactionTrigger: windowLimits.compactionTrigger }),
      ...(windowLimits.reserve === undefined ? {} : { reserve: windowLimits.reserve }),
      lastOutput: cached.lastUsage?.output ?? 0,
      lastReasoning: cached.lastUsage?.reasoning ?? 0,
      ...(modelRef === undefined ? {} : { model: modelRef }),
    },
    cache: cached.cache,
    reconcile: cached.reconcile,
    reasoningNativeBytes: cached.reasoningNativeBytes,
    reasoningDroppedOnTurn: cached.reasoningDroppedOnTurn,
    media: cached.media,
    prompt,
    buckets: cached.buckets.map((bucket) =>
      bucket.items.length <= topItems ? bucket : { ...bucket, items: bucket.items.slice(0, topItems) },
    ),
    steps: cached.steps,
  }
})

type WindowLimits = {
  readonly limit?: number
  readonly compactionTrigger?: number
  readonly reserve?: number
}

const resolveWindowLimits = Effect.fnUntraced(function* (
  modelRef: Model.Ref | undefined,
): Effect.fn.Return<WindowLimits> {
  if (!modelRef) return {}
  const models = Option.getOrUndefined(yield* Effect.serviceOption(Model.Service))
  if (!models) return {}
  const info = yield* models.get(modelRef.providerID, modelRef.id)
  if (!info) return {}
  const limit = nonNegInt(SessionCompaction.inputWindow(info.limit))
  if (limit <= 0) return {}
  const config = Option.getOrUndefined(yield* Effect.serviceOption(Config.Service))
  const buffer = config ? latestCompactionBuffer(yield* config.entries()) : undefined
  const ceiling = SessionCompaction.calculateCeiling(info.limit, buffer)
  if (!Number.isFinite(ceiling)) return { limit }
  const compactionTrigger = Math.max(0, Math.min(limit, Math.round(ceiling)))
  return {
    limit,
    compactionTrigger,
    reserve: Math.max(0, limit - compactionTrigger),
  }
})

function latestCompactionBuffer(entries: readonly Entry[]): SessionCompaction.Settings["buffer"] {
  let buffer: SessionCompaction.Settings["buffer"]
  for (const entry of entries) {
    if (entry.type === "document" && entry.info.compaction?.buffer !== undefined) buffer = entry.info.compaction.buffer
  }
  return buffer
}

function fallbackPrompt(includeText: boolean): Prompt {
  const baseSystem = SessionSystemPrompt.make([])
  const tokens = estimatePromptTokens(baseSystem)
  return {
    available: false,
    source: "estimated",
    systemChars: baseSystem.length,
    systemTokens: tokens,
    toolChars: 0,
    toolTokens: 0,
    toolCount: 0,
    system: [
      {
        label: "base system prompt",
        source: "core/system",
        chars: baseSystem.length,
        tokens,
        ...(includeText ? { text: baseSystem } : {}),
      },
    ],
    tools: [],
  }
}

const resolvePrompt = Effect.fnUntraced(function* (
  db: DatabaseService,
  sessionID: SessionSchema.ID,
  targetLocation: { readonly directory: string; readonly workspaceID: string | undefined },
  includeText: boolean,
): Effect.fn.Return<Prompt> {
  const sessionContext = Option.getOrUndefined(yield* Effect.serviceOption(SessionContext.Service))
  const location = Option.getOrUndefined(yield* Effect.serviceOption(Location.Service))
  if (!sessionContext || !location) return fallbackPrompt(includeText)
  if (location.directory !== targetLocation.directory || location.workspaceID !== targetLocation.workspaceID) {
    return fallbackPrompt(includeText)
  }

  // Mirrors SessionModelRequest.baseTranscript without triggering session.context plugin hooks (which have side effects).
  const selection = yield* sessionContext.select(sessionID).pipe(Effect.orElseSucceed(() => undefined))
  if (!selection) return fallbackPrompt(includeText)

  const stateRow = yield* db
    .select({ initialValues: InstructionStateTable.initial_values })
    .from(InstructionStateTable)
    .where(eq(InstructionStateTable.session_id, sessionID))
    .get()
    .pipe(Effect.orDie)

  const initial: ReadonlyArray<Instructions.Rendered> = stateRow
    ? yield* Effect.gen(function* () {
        const blobs = yield* loadInstructionBlobs(db, Object.values(stateRow.initialValues))
        const values: Record<string, Schema.Json> = {}
        for (const [key, hash] of Object.entries(stateRow.initialValues)) {
          const blob = blobs.get(hash)
          if (blob !== undefined) values[key] = blob
        }
        return Instructions.renderInitial(selection.instructions, values)
      })
    : yield* Effect.gen(function* () {
        const observed = yield* Instructions.read(selection.instructions)
        const admission = yield* Instructions.diff(observed).pipe(Effect.orElseSucceed(() => undefined))
        if (!admission) return []
        const values: Record<string, Schema.Json> = {}
        for (const [key, hash] of Object.entries(admission.delta)) {
          if (typeof hash === "string" && Object.hasOwn(admission.blobs, hash)) {
            const blob = admission.blobs[hash]
            if (blob !== undefined) values[key] = blob
          }
        }
        return Instructions.renderInitial(selection.instructions, values)
      })

  const baseSystemText = selection.agent.info.system
    ? selection.agent.info.system
    : SessionSystemPrompt.make(selection.tools.definitions.map((tool) => tool.name))

  const system: PromptPart[] = []
  if (baseSystemText.length > 0) {
    system.push({
      label: selection.agent.info.system ? `agent: ${selection.agent.id}` : "base system prompt",
      source: selection.agent.info.system ? `agent/${selection.agent.id}` : "core/system",
      chars: baseSystemText.length,
      tokens: estimatePromptTokens(baseSystemText),
      ...(includeText ? { text: baseSystemText } : {}),
    })
  }
  for (const part of initial) {
    if (part.text.length === 0) continue
    system.push({
      label: labelForInstructionSource(part.key),
      source: part.key,
      chars: part.text.length,
      tokens: estimatePromptTokens(part.text),
      ...(includeText ? { text: part.text } : {}),
    })
  }

  const instructionsJoined = Instructions.join(initial)
  const systemChars = baseSystemText.length + instructionsJoined.length
  const systemTokens =
    estimatePromptTokens(baseSystemText) +
    (instructionsJoined.length > 0 ? estimatePromptTokens(instructionsJoined) : 0)

  const tools: PromptPart[] = []
  let toolChars = 0
  for (const tool of selection.tools.definitions) {
    const payload = JSON.stringify({
      name: tool.name,
      description: tool.description,
      inputSchema: tool.inputSchema,
      ...(tool.outputSchema === undefined ? {} : { outputSchema: tool.outputSchema }),
    })
    const chars = payload.length
    toolChars += chars
    tools.push({
      label: tool.name,
      source: `tool/${tool.name}`,
      chars,
      tokens: estimatePromptTokens(payload),
      ...(includeText ? { text: payload } : {}),
    })
  }

  return {
    available: true,
    source: "live",
    systemChars,
    systemTokens,
    toolChars,
    toolTokens: toolChars > 0 ? Math.round(toolChars / 3.5) : 0,
    toolCount: tools.length,
    system,
    tools,
  }
})

function estimatePromptTokens(text: string) {
  return text.length > 0 ? Math.round(text.length / 3.5) : 0
}

function labelForInstructionSource(key: string) {
  if (key === "core/codemode") return "Code Mode catalog"
  if (key === "core/codemode-agents") return "agent()/llm() guide"
  if (key === "core/mcp-guidance") return "MCP server instructions"
  if (key === "core/reference-guidance") return "project references"
  if (key === "core/skill-guidance") return "skills index"
  if (key === "core/machines/v2" || key === "core/machines") return "machines guidance"
  if (key === "core/instructions") return "AGENTS.md instructions"
  if (key === "core/cwd-instructions") return "cwd AGENTS.md instructions"
  if (key === "core/date") return "current date"
  if (key === "core/environment") return "environment"
  if (key === "core/agent") return "agent instructions"
  if (key.startsWith("api/")) return `entry: ${key.slice(4)}`
  return key.replace(/^core\//, "")
}

const compute = Effect.fnUntraced(function* (
  db: DatabaseService,
  sessionID: SessionSchema.ID,
  throughSeq: number,
  rawSessionModel: { readonly id: string; readonly providerID: string; readonly variant?: string } | null,
): Effect.fn.Return<CachedUsage> {
  const [completedCompactions, lastAssistantRow] = yield* Effect.all(
    [
      db
        .select({
          seq: SessionMessageTable.seq,
          data: SessionMessageTable.data,
        })
        .from(SessionMessageTable)
        .where(
          and(
            eq(SessionMessageTable.session_id, sessionID),
            eq(SessionMessageTable.type, "compaction"),
            sql`json_extract(${SessionMessageTable.data}, '$.status') = 'completed'`,
          ),
        )
        .orderBy(desc(SessionMessageTable.seq))
        .all()
        .pipe(Effect.orDie),
      db
        .select({ model: sql<string | null>`json_extract(${SessionMessageTable.data}, '$.model')` })
        .from(SessionMessageTable)
        .where(and(eq(SessionMessageTable.session_id, sessionID), eq(SessionMessageTable.type, "assistant")))
        .orderBy(desc(SessionMessageTable.seq))
        .limit(1)
        .get()
        .pipe(Effect.orDie),
    ],
    { concurrency: "unbounded" },
  )

  const sessionModelRef = rawSessionModel ? toModelRef(rawSessionModel) : undefined
  const targetModelRef = parseJsonModelRef(lastAssistantRow?.model) ?? sessionModelRef
  const compactionCount = completedCompactions.length

  // Match history.ts: a native provider checkpoint only bounds history when replayable on the target model.
  // When skipped, record its seq so system messages before it (retired by its epoch advance) are excluded.
  let startSeq = 0
  let latestNativeSeq: number | undefined
  for (const row of completedCompactions) {
    if (!isRecord(row.data)) continue
    const upgraded = SessionLegacy.message("compaction", row.data)
    const native = isRecord(upgraded.native) ? upgraded.native : undefined
    if (native?.messages === undefined) {
      startSeq = row.seq
      break
    }
    if (latestNativeSeq === undefined || row.seq > latestNativeSeq) latestNativeSeq = row.seq
    if (isReplayableNativeCompaction(upgraded, targetModelRef)) {
      startSeq = row.seq
      break
    }
  }

  const [messages, parts, blobRows, instructionState] = yield* Effect.all(
    [
      db
        .select({
          id: SessionMessageTable.id,
          seq: SessionMessageTable.seq,
          type: SessionMessageTable.type,
          data: SessionMessageTable.data,
        })
        .from(SessionMessageTable)
        .where(and(eq(SessionMessageTable.session_id, sessionID), gte(SessionMessageTable.seq, startSeq)))
        .orderBy(asc(SessionMessageTable.seq))
        .all()
        .pipe(Effect.orDie),
      db
        .select({
          messageID: SessionPartTable.message_id,
          ordinal: SessionPartTable.ordinal,
          data: SessionPartTable.data,
        })
        .from(SessionPartTable)
        .innerJoin(SessionMessageTable, eq(SessionPartTable.message_id, SessionMessageTable.id))
        .where(
          and(
            eq(SessionPartTable.session_id, sessionID),
            eq(SessionMessageTable.session_id, sessionID),
            gte(SessionMessageTable.seq, startSeq),
          ),
        )
        .orderBy(asc(SessionPartTable.message_id), asc(SessionPartTable.ordinal))
        .all()
        .pipe(Effect.orDie),
      // Select ONLY blob metadata — never read `blob.data`.
      db
        .select({
          messageID: BlobRefTable.message_id,
          hash: BlobTable.hash,
          mime: BlobTable.mime,
          bytes: BlobTable.bytes,
          width: BlobTable.width,
          height: BlobTable.height,
        })
        .from(BlobRefTable)
        .innerJoin(BlobTable, eq(BlobTable.hash, BlobRefTable.hash))
        .innerJoin(SessionMessageTable, eq(BlobRefTable.message_id, SessionMessageTable.id))
        .where(
          and(
            eq(BlobRefTable.session_id, sessionID),
            eq(SessionMessageTable.session_id, sessionID),
            gte(SessionMessageTable.seq, startSeq),
          ),
        )
        .all()
        .pipe(Effect.orDie),
      db
        .select({
          initialValues: InstructionStateTable.initial_values,
          epochStart: InstructionStateTable.epoch_start,
        })
        .from(InstructionStateTable)
        .where(eq(InstructionStateTable.session_id, sessionID))
        .get()
        .pipe(Effect.orDie),
    ],
    { concurrency: "unbounded" },
  )

  const initialValues = instructionState?.initialValues
  const instructionEpochStart = instructionState?.epochStart
  const instructionBlobs = initialValues
    ? yield* loadInstructionBlobs(db, Object.values(initialValues))
    : new Map<string, Schema.Json | null>()

  const home = process.env.USERPROFILE || process.env.HOME || ""
  const activeModelRef = findLastAssistantModel(messages) ?? targetModelRef
  const buckets = createBuckets()
  const baseline = applyInstructionBaseline(buckets, initialValues, instructionBlobs, home)

  const partsByMsg = new Map<SessionMessage.ID, unknown[]>()
  for (const part of parts) {
    const existing = partsByMsg.get(part.messageID)
    if (existing) existing.push(part.data)
    else partsByMsg.set(part.messageID, [part.data])
  }

  let blobCount = 0
  let blobBytes = 0
  const dims: MediaDim[] = []
  const blobBytesByHash = new Map<string, number>()
  for (const row of blobRows) {
    const size = nonNegInt(row.bytes)
    blobBytesByHash.set(row.hash, size)
    if (isTextAttachmentMime(row.mime)) continue
    blobCount += 1
    blobBytes += size
    if (row.width !== null && row.height !== null && row.width > 0 && row.height > 0 && dims.length < MAX_MEDIA_DIMS) {
      dims.push({ width: nonNegInt(row.width), height: nonNegInt(row.height), mime: row.mime })
    }
  }

  let codeInTok = 0
  let codeOutTok = 0
  let execPureCount = 0
  let execMixedCount = 0
  let skillLoadedCount = 0
  let mcpUpdateCount = 0
  let cmUpdateCount = 0
  let reasoningNativeBytes = 0
  let reasoningDroppedOnTurn = false
  let msgMediaCount = 0
  let msgMediaBytes = 0
  let mediaMeasuredTok = 0
  let mediaMeasuredCount = 0

  const steps: Step[] = []
  let pendOut: PendingEntry[] = []
  let pendIn: PendingEntry[] = []
  let pendRsnItems: Array<{ readonly chars: number; readonly est: number }> = []
  let pendImgs = 0
  let pendPdfs = 0
  let pendImgLabel = ""

  let prevPrompt: number | undefined
  let prevOutTok = 0
  let prevRsnTok = 0
  let prevModelKey = ""
  let prevModelRef: Model.Ref | undefined
  let prevWasUser = false
  let afterCompactFlag = startSeq > 0
  let lastUsage: LastUsage | undefined
  let execSeq = 0
  let totIn = 0
  let totCr = 0
  let totCw = 0
  let cacheMisses = 0
  let calChars = 0
  let calToks = 0
  let turnRsnLive = 0
  let rsnSeq = 0
  let gidSeq = 0
  const nextGid = (cat: BucketID) => `${cat}-${++gidSeq}`

  const subtractBucket = (bucket: MutableBucket, amount: number, order: "newest" | "oldest") => {
    const remove = Math.min(bucket.est, Math.max(0, Math.round(amount)))
    if (remove <= 0) return 0
    bucket.est -= remove
    const fromEst = Math.min(bucket.estOnlyTok, remove)
    bucket.estOnlyTok -= fromEst
    const rem = remove - fromEst
    const fromDelta = Math.min(bucket.deltaTok, rem)
    bucket.deltaTok -= fromDelta
    bucket.provTok = Math.max(0, bucket.provTok - (rem - fromDelta))
    pruneBucketItems(bucket, remove, order)
    return remove
  }

  const subtractReasoning = (amount: number) => {
    subtractBucket(buckets.reasoning, amount, "newest")
  }

  const subtractMedia = (amount: number) => {
    const removed = subtractBucket(buckets.media, amount, "oldest")
    if (removed > 0) mediaMeasuredTok = Math.max(0, mediaMeasuredTok - removed)
  }

  const rescalePriorBuckets = (ratio: number) => {
    for (const id of BUCKET_ORDER) {
      const bucket = buckets[id]
      if (bucket.est <= 0) continue
      const nextEst = Math.max(0, Math.round(bucket.est * ratio))
      const nextProv = Math.round(bucket.provTok * ratio)
      const nextDelta = Math.round(bucket.deltaTok * ratio)
      bucket.est = nextEst
      bucket.provTok = Math.min(nextEst, nextProv)
      bucket.deltaTok = Math.min(Math.max(0, nextEst - bucket.provTok), nextDelta)
      bucket.estOnlyTok = Math.max(0, nextEst - bucket.provTok - bucket.deltaTok)
      bucket.items = bucket.items
        .map((item) => {
          const tokens = Math.round(item.tokens * ratio)
          return {
            ...item,
            tokens,
            ...(item.inTok === undefined ? {} : { inTok: Math.round(item.inTok * ratio) }),
            ...(item.outTok === undefined ? {} : { outTok: Math.round(item.outTok * ratio) }),
          }
        })
        .filter((item) => item.tokens > 0)
      if (bucket.est === 0) bucket.count = 0
    }
    codeInTok = Math.round(codeInTok * ratio)
    codeOutTok = Math.round(codeOutTok * ratio)
    mediaMeasuredTok = Math.round(mediaMeasuredTok * ratio)
  }

  const commitPending = (
    prompt: number,
    delta: number,
    isFirst: boolean,
    afterUser: boolean,
    modelSwitched: boolean,
    stepIndex: number,
  ) => {
    const outEst = pendOut.reduce((sum, entry) => sum + entry.est, 0)
    const inEst = pendIn.reduce((sum, entry) => sum + entry.est, 0)
    const inChars = pendIn.reduce((sum, entry) => sum + entry.chars, 0)
    let outAlloc = pendOut.map((entry) => entry.est)
    let inAlloc = pendIn.map((entry) => entry.est)
    let outSource: Measurement = "estimated"
    let inSource: Measurement = "estimated"
    let rsnAdd = 0
    let imgAdd = 0

    if (isFirst) {
      rsnAdd = pendRsnItems.reduce((sum, entry) => sum + entry.est, 0)
    } else if (modelSwitched) {
      if (delta < 0 && buckets.reasoning.est > 0) {
        subtractReasoning(-delta + prevOutTok + inEst)
      }
      // Rebase prior bucket totals to the new model's tokenizer before attributing the new step.
      const curSum = BUCKET_ORDER.reduce((sum, id) => sum + Math.max(0, buckets[id].est), 0)
      const targetPrior = Math.max(0, prompt - outEst - inEst)
      if (curSum > 0 && targetPrior > 0) {
        const ratio = Math.max(0.45, Math.min(2.2, targetPrior / curSum))
        if (Math.abs(ratio - 1) > 0.02) rescalePriorBuckets(ratio)
      }
      turnRsnLive = 0
      calChars = 0
      calToks = 0
    } else if (delta < 0) {
      // Provider shrank context (turn reasoning drop across user turn, or mid-turn boundImages eviction).
      const drop = -delta
      if (afterUser && turnRsnLive > 0) {
        reasoningDroppedOnTurn = true
        subtractReasoning(Math.min(turnRsnLive, drop + prevOutTok + inEst))
        turnRsnLive = 0
      } else if (!afterUser && drop >= 800 && buckets.media.est > 0) {
        subtractMedia(drop + prevOutTok + inEst)
      }
      if (prevOutTok > 0 && pendOut.length > 0) {
        outAlloc = distribute(pendOut, prevOutTok)
        outSource = "provider"
      }
    } else {
      // Exact provider delta >= 0: apply prevOutTok and prevRsnTok before fitting text/image inputs.
      const outTarget = prevOutTok > 0 && pendOut.length > 0 ? prevOutTok : outEst
      const usedOut = Math.min(outTarget, delta)
      if (pendOut.length > 0) {
        outAlloc = distribute(pendOut, usedOut)
        if (prevOutTok > 0) outSource = "provider"
      }
      const remAfterOut = Math.max(0, delta - usedOut)
      const rsnTarget = prevRsnTok > 0 ? prevRsnTok : pendRsnItems.reduce((sum, entry) => sum + entry.est, 0)
      const avgCpt = calToks >= 2000 ? Math.max(1.8, Math.min(4.5, calChars / calToks)) : 3.1
      const inEstCal = inChars > 0 ? Math.round(inChars / avgCpt) : 0

      if (pendImgs === 0) {
        if (rsnTarget > 0) {
          const gapWithoutRsn = remAfterOut - inEstCal
          if (afterUser && gapWithoutRsn < rsnTarget * 0.35) {
            reasoningDroppedOnTurn = true
            rsnAdd = 0
            if (gapWithoutRsn < -200 && turnRsnLive > 0) subtractReasoning(Math.min(turnRsnLive, -gapWithoutRsn))
            turnRsnLive = 0
          } else {
            rsnAdd = Math.min(rsnTarget, Math.max(0, remAfterOut - Math.round(inChars / 6.5)))
          }
        }
        if (afterUser && turnRsnLive > 0 && remAfterOut < inEstCal - 200) {
          subtractReasoning(Math.min(turnRsnLive, inEstCal - remAfterOut))
          reasoningDroppedOnTurn = true
          turnRsnLive = 0
        }
        if (afterUser) turnRsnLive = 0
        const inBudget = Math.max(0, remAfterOut - rsnAdd)
        if (pendIn.length > 0 && inChars > 0 && inBudget > 0) {
          const cpt = inChars / inBudget
          if (cpt >= 0.9 && cpt <= 7.5) {
            inAlloc = distribute(pendIn, inBudget)
            inSource = "delta"
            if (inChars >= 400 && cpt >= 1.5 && cpt <= 5.0) {
              calChars += inChars
              calToks += inBudget
            }
          }
        } else if (pendIn.length === 0 && rsnTarget > 0 && remAfterOut > rsnAdd && remAfterOut <= rsnTarget * 1.15) {
          rsnAdd = remAfterOut
        }
      } else {
        // Step carries image/PDF payloads: attribute exact image residual when per-image cost is plausible.
        if (rsnTarget > 0 && (!afterUser || remAfterOut > rsnTarget + inEstCal + pendImgs * 180)) {
          rsnAdd = Math.min(rsnTarget, Math.max(0, remAfterOut - inEstCal))
        }
        const remForInAndImg = Math.max(0, remAfterOut - rsnAdd)
        const textUse = Math.min(remForInAndImg, inEstCal)
        if (pendIn.length > 0) inAlloc = distribute(pendIn, textUse)
        const imgCand = remForInAndImg - textUse
        const perImg = imgCand / pendImgs
        const maxMediaTok = (pendImgs - pendPdfs) * 6_000 + pendPdfs * 60_000
        if (perImg >= 120 && imgCand <= maxMediaTok && textUse <= Math.max(4200, imgCand * 3.5)) {
          imgAdd = imgCand
          mediaMeasuredTok += imgAdd
          mediaMeasuredCount += pendImgs
        }
      }
    }

    const merged = new Map<string, MergedItem>()
    const stepItems: Array<{ readonly cat: BucketID; readonly label: string; readonly tokens: number }> = []
    const record = (entry: PendingEntry, tok: number, isOut: boolean, source: Measurement) => {
      if (tok <= 0) return
      addBucketTokens(buckets[entry.cat], tok, source)
      if (entry.isCm) {
        if (isOut) codeInTok += tok
        else codeOutTok += tok
      }
      const existing = merged.get(entry.gid)
      if (existing) {
        existing.tokens += tok
        if (isOut) existing.inTok += tok
        else existing.outTok += tok
        return
      }
      merged.set(entry.gid, {
        id: entry.gid,
        cat: entry.cat,
        label: entry.label,
        detail: entry.detail,
        detailFixed: entry.detailFixed ?? true,
        tokens: tok,
        inTok: isOut ? tok : 0,
        outTok: isOut ? 0 : tok,
        step: stepIndex,
      })
    }

    pendOut.forEach((entry, i) => record(entry, outAlloc[i] ?? 0, true, outSource))
    pendIn.forEach((entry, i) => record(entry, inAlloc[i] ?? 0, false, inSource))

    for (const item of merged.values()) {
      buckets[item.cat].count += 1
      if (item.cat === "codemode" && item.inTok + item.outTok > 0 && !item.detailFixed) {
        const outPct = Math.round((item.outTok / (item.inTok + item.outTok)) * 100)
        item.detail = `${item.detail ? `${item.detail} · ` : ""}${outPct}% out`
      }
      buckets[item.cat].items.push({
        id: item.id,
        label: item.label,
        ...(item.detail ? { detail: item.detail } : {}),
        tokens: item.tokens,
        ...(item.inTok > 0 ? { inTok: item.inTok } : {}),
        ...(item.outTok > 0 ? { outTok: item.outTok } : {}),
        step: item.step,
      })
      stepItems.push({ cat: item.cat, label: item.label, tokens: item.tokens })
    }

    if (rsnAdd > 0) {
      addBucketTokens(buckets.reasoning, rsnAdd, prevRsnTok > 0 ? "provider" : "estimated")
      buckets.reasoning.count += Math.max(1, pendRsnItems.length)
      turnRsnLive += rsnAdd
      rsnSeq += 1
      const label = `step #${Math.max(1, stepIndex - 1)} thinking`
      buckets.reasoning.items.push({
        id: `rsn-${rsnSeq}`,
        label,
        detail: prevRsnTok > 0 ? "provider measured" : "visible text",
        tokens: rsnAdd,
        outTok: rsnAdd,
        step: stepIndex,
      })
      stepItems.push({ cat: "reasoning", label, tokens: rsnAdd })
    }

    if (imgAdd > 0) {
      addBucketTokens(buckets.media, imgAdd, "delta")
      buckets.media.count += pendImgs
      const perImg = Math.round(imgAdd / pendImgs)
      const allPdf = pendPdfs > 0 && pendPdfs === pendImgs
      const label =
        pendImgLabel ||
        (allPdf
          ? `${pendPdfs} ${pendPdfs === 1 ? "PDF" : "PDFs"}`
          : `${pendImgs} ${pendImgs === 1 ? "image" : "images"}`)
      buckets.media.items.push({
        id: `img-s-${stepIndex}`,
        label,
        detail: allPdf ? `~${perImg} tok/pdf` : `~${perImg} tok/img`,
        tokens: imgAdd,
        outTok: imgAdd,
        step: stepIndex,
      })
      stepItems.push({ cat: "media", label, tokens: imgAdd })
    }

    pendOut = []
    pendIn = []
    pendRsnItems = []
    pendImgs = 0
    pendPdfs = 0
    pendImgLabel = ""
    return stepItems
  }

  for (const message of messages) {
    const data: unknown = message.data
    if (!isRecord(data)) continue

    if (message.type === "user") {
      prevWasUser = true
      const skills = Array.isArray(data.skills) ? data.skills : []
      for (const skill of skills) {
        if (!isRecord(skill)) continue
        const skillText = readString(skill.text)
        if (skillText.length === 0) continue
        skillLoadedCount += 1
        pendIn.push({
          gid: nextGid("skills"),
          cat: "skills",
          label: readString(skill.name) || readString(skill.id) || "skill",
          detail: "inline skill",
          chars: skillText.length,
          est: Math.round(skillText.length / 3.8),
        })
      }
      const text = readString(data.text)
      if (text.length > 0) {
        const preview = text.replace(/\s+/g, " ").trim().slice(0, 38)
        pendIn.push({
          gid: nextGid("chat"),
          cat: "chat",
          label: preview ? `user: ${preview}` : "user message",
          detail: "prose",
          chars: text.length,
          est: Math.round(text.length / 4),
        })
      }
      const files = Array.isArray(data.files) ? data.files : []
      for (const file of files) {
        if (!isRecord(file)) continue
        const mime = readString(file.mime)
        const name = readString(file.name)
        const decodedBytes = attachmentBytes(file, blobBytesByHash)
        if (isTextAttachmentMime(mime)) {
          if (decodedBytes > 0) {
            pendIn.push({
              gid: nextGid("files"),
              cat: "files",
              label: shortPath(name || "attached file"),
              detail: "user attachment",
              chars: decodedBytes,
              est: Math.round(decodedBytes / 3.1),
            })
          }
          continue
        }
        msgMediaCount += 1
        msgMediaBytes += decodedBytes
        pendImgs += 1
        if (mime.toLowerCase() === "application/pdf") pendPdfs += 1
        if (!pendImgLabel && name) pendImgLabel = shortPath(name)
      }
      continue
    }

    if (message.type === "location-switched") {
      const loc = isRecord(data.location) ? data.location : undefined
      const directory = readString(loc?.directory)
      if (directory.length > 0) {
        const notice = `The working directory has been changed to ${directory}.`
        pendIn.push({
          gid: nextGid("notices"),
          cat: "notices",
          label: `cwd: ${shortPath(directory) || directory}`.slice(0, 44),
          detail: "location switched",
          chars: notice.length,
          est: Math.max(1, Math.round(notice.length / 4)),
        })
      }
      continue
    }

    if (message.type === "model-switched") {
      const entry = classifyModelSwitched(data, activeModelRef)
      if (entry) {
        pendIn.push({
          gid: nextGid("notices"),
          cat: "notices",
          ...entry,
        })
      }
      continue
    }

    if (message.type === "skill") {
      skillLoadedCount += 1
      const text = readString(data.text)
      if (text.length > 0) {
        pendIn.push({
          gid: nextGid("skills"),
          cat: "skills",
          label: readString(data.name) || readString(data.skill) || "skill",
          detail: "loaded skill",
          chars: text.length,
          est: Math.round(text.length / 3.8),
        })
      }
      continue
    }

    if (message.type === "system") {
      // Retired system updates before a skipped native checkpoint or instruction epoch are folded into baseline (history.ts).
      if (latestNativeSeq !== undefined && message.seq < latestNativeSeq) continue
      const metadata = isRecord(data.metadata) ? data.metadata : undefined
      if (
        metadata?.notice === "instructions" &&
        instructionEpochStart !== undefined &&
        message.seq < instructionEpochStart
      ) {
        continue
      }
      const rawText = readString(data.text)
      if (rawText.length === 0) continue
      const spans = routeSystemUpdate(rawText, readString(data.description), metadata, home, {
        nextCm: () => ++cmUpdateCount,
        nextMcp: () => ++mcpUpdateCount,
      })
      for (const span of spans) {
        pendIn.push({
          gid: nextGid(span.cat),
          cat: span.cat,
          label: span.label.slice(0, 44),
          detail: span.detail,
          chars: span.chars,
          est: Math.max(1, Math.round(span.chars / 3.5)),
        })
      }
      continue
    }

    if (message.type === "synthetic") {
      const text = readString(data.text)
      if (text.length > 0) {
        for (const classified of classifySynthetic(data, text, home)) {
          pendIn.push({
            gid: nextGid(classified.cat),
            cat: classified.cat,
            label: classified.label,
            detail: classified.detail,
            chars: classified.chars,
            est: classified.est,
          })
        }
      }
      continue
    }

    if (message.type === "shell") {
      // Background shell results enter context once, through their completion inbox item (to-llm-message.ts).
      if (isRecord(data.metadata) && data.metadata.background === true) continue
      const command = readString(data.command)
      const outputText = isRecord(data.output) ? readString(data.output.output) : readString(data.output)
      const rendered = `The following shell command was executed by the user:\n\nCommand:\n${command}\n\nOutput:\n${outputText}`
      if (command.length > 0 || outputText.length > 0) {
        pendIn.push({
          gid: nextGid("shell"),
          cat: "shell",
          label: (command || "shell").slice(0, 42),
          detail: "user shell",
          chars: rendered.length,
          est: Math.round(rendered.length / 3.1),
        })
      }
      continue
    }

    if (message.type === "compaction") {
      if (data.status !== "completed") continue
      const upgraded = SessionLegacy.message("compaction", data)
      const native = isRecord(upgraded.native) ? upgraded.native : undefined
      if (native?.messages !== undefined && !isReplayableNativeCompaction(upgraded, activeModelRef)) {
        // Skipped native checkpoints are not replayed when switching models (history.ts).
        continue
      }
      const entries = yield* loadCompactionEntries(db, sessionID, message.id, message.seq, upgraded)
      for (const entry of entries) {
        pendIn.push({
          gid: nextGid("compaction"),
          cat: "compaction",
          ...entry,
        })
      }
      afterCompactFlag = true
      continue
    }

    if (message.type !== "assistant") continue

    const parsedModel = parseModelRef(data.model)
    const modelRef = parsedModel ?? prevModelRef
    const modelKey = parsedModel ? `${parsedModel.providerID}/${parsedModel.id}` : prevModelKey

    if (isRecord(data.tokens)) {
      const cache = isRecord(data.tokens.cache) ? data.tokens.cache : undefined
      const inp = nonNegInt(data.tokens.input)
      const cr = nonNegInt(cache?.read)
      const cw = nonNegInt(cache?.write)
      const out = nonNegInt(data.tokens.output)
      const rsn = nonNegInt(data.tokens.reasoning)
      const prompt = inp + cr + cw

      if (prompt > 0) {
        const isFirst = prevPrompt === undefined
        const delta = isFirst ? prompt : prompt - prevPrompt
        const modelSwitched = prevModelKey !== "" && modelKey !== "" && modelKey !== prevModelKey
        const stepIdx = steps.length + 1
        const stepItems = commitPending(prompt, delta, isFirst, prevWasUser, modelSwitched, stepIdx)
        const primaryCat = pickPrimaryCategory(stepItems, isFirst)
        const topItem = stepItems.toSorted((a, b) => b.tokens - a.tokens)[0]
        const rawLabel = isFirst ? "initial request" : (topItem?.label ?? (prevWasUser ? "user turn" : "continuation"))

        steps.push({
          index: stepIdx,
          messageID: message.id,
          prompt,
          delta,
          cacheRead: cr,
          cachePct: Math.round((cr / prompt) * 100),
          modelSwitched,
          afterCompaction: afterCompactFlag && isFirst,
          primaryCat,
          label: rawLabel.slice(0, 36),
        })

        prevPrompt = prompt
        prevOutTok = out
        prevRsnTok = rsn
        prevModelKey = modelKey
        prevModelRef = modelRef
        prevWasUser = false
        afterCompactFlag = false
        totIn += inp
        totCr += cr
        totCw += cw
        if (steps.length > 1 && cr / prompt < 0.5) cacheMisses += 1
        lastUsage = { prompt, input: inp, cacheRead: cr, cacheWrite: cw, output: out, reasoning: rsn, model: modelRef }
      }
    }

    // Legacy v2 sessions store assistant parts inline on `session_message.data.content`.
    const tableParts = partsByMsg.get(message.id)
    const partList = tableParts && tableParts.length > 0 ? tableParts : Array.isArray(data.content) ? data.content : []

    for (const part of partList) {
      if (!isRecord(part)) continue
      if (part.type === "text") {
        const text = readString(part.text)
        if (text.length === 0) continue
        const preview = text.replace(/\s+/g, " ").trim().slice(0, 34)
        pendOut.push({
          gid: nextGid("chat"),
          cat: "chat",
          label: preview ? `reply: ${preview}` : "assistant reply",
          detail: "prose",
          chars: text.length,
          est: Math.round(text.length / 4),
        })
        continue
      }

      if (part.type === "reasoning") {
        if (part.native !== undefined && part.native !== null) {
          reasoningNativeBytes += JSON.stringify(part.native).length
        }
        const text = readString(part.text)
        if (text.length > 0) pendRsnItems.push({ chars: text.length, est: Math.round(text.length / 4) })
        continue
      }

      if (part.type !== "tool") continue

      const toolName = readString(part.name) || "tool"
      const state = isRecord(part.state) ? part.state : {}
      const stateInput = isRecord(state.input) ? state.input : undefined
      const inputStr = typeof state.input === "string" ? state.input : JSON.stringify(state.input ?? "")

      let outChars = 0
      let partImgs = 0
      let partPdfs = 0
      const contentItems = Array.isArray(state.content) ? state.content : []
      for (const content of contentItems) {
        if (!isRecord(content)) continue
        if (content.type === "text") {
          outChars += readString(content.text).length
          continue
        }
        partImgs += 1
        const contentMime =
          readString(content.mime) || (isRecord(content.media) ? readString(content.media.mediaType) : "")
        if (contentMime.toLowerCase() === "application/pdf") partPdfs += 1
        msgMediaCount += 1
        msgMediaBytes += toolMediaBytes(content, blobBytesByHash)
      }
      if (state.error !== undefined && state.error !== null) outChars += JSON.stringify(state.error).length
      if (partImgs > 0) {
        pendImgs += partImgs
        pendPdfs += partPdfs
        const inputPath = readString(stateInput?.path)
        if (!pendImgLabel && inputPath) pendImgLabel = shortPath(inputPath)
      }

      const inChars = inputStr.length
      if (inChars + outChars <= 0) continue

      const classified = classifyToolCall(toolName, stateInput, state.metadata, () => ++execSeq)
      if (classified.execKind === "pure") execPureCount += 1
      if (classified.execKind === "mixed") execMixedCount += 1
      if (classified.loadedSkill) skillLoadedCount += 1

      const gid = nextGid(classified.cat)
      const label = classified.label.slice(0, 44)
      if (inChars > 0) {
        pendOut.push({
          gid,
          cat: classified.cat,
          label,
          detail: classified.detail,
          chars: inChars,
          est: Math.round(inChars / 3.1),
          isCm: classified.isCm,
          detailFixed: classified.detailFixed,
        })
      }
      if (outChars > 0) {
        pendIn.push({
          gid,
          cat: classified.cat,
          label,
          detail: classified.detail,
          chars: outChars,
          est: Math.round(outChars / 3.1),
          isCm: classified.isCm,
          detailFixed: classified.detailFixed,
        })
      }
    }
  }

  // Trailing pendOut/pendIn emitted after the last measured assistant prompt are not in `window.measured` yet.
  const measured = lastUsage?.prompt ?? 0
  const estTotal = BUCKET_ORDER.reduce((sum, id) => sum + Math.max(0, buckets[id].est), 0)
  const { reconcile, scale } = buildReconcile(measured, estTotal)
  const usedDenom = measured > 0 && reconcile.kind !== "mismatch" ? measured : Math.max(1, estTotal)

  const builtBuckets: Bucket[] = []
  for (const id of BUCKET_ORDER) {
    const bucket = buckets[id]
    const est = Math.max(0, bucket.est)
    if (est <= 0) continue
    const tokens = reconcile.kind === "mismatch" || measured <= 0 ? est : Math.round(est * scale)
    const meta = buildBucketMeta(id, {
      codeInTok,
      codeOutTok,
      execPureCount,
      execMixedCount,
      skillIndexCount: baseline.skillIndexCount,
      skillLoadedCount,
      cmUpdateCount,
      mcpUpdateCount,
      baseRendered: baseline.rendered,
    })
    builtBuckets.push({
      id,
      group: SETUP_BUCKETS.has(id) ? "setup" : "session",
      tokens,
      shareUsed: usedDenom > 0 ? tokens / usedDenom : 0,
      count: nonNegInt(bucket.count),
      measured: measurementKind(bucket),
      ...(meta === undefined ? {} : { meta }),
      items: bucket.items.toSorted((a, b) => b.tokens - a.tokens).slice(0, MAX_TOP_ITEMS),
    })
  }
  builtBuckets.sort((a, b) => b.tokens - a.tokens || buckets[b.id].est - buckets[a.id].est)

  const lastIn = lastUsage?.input ?? 0
  const lastRead = lastUsage?.cacheRead ?? 0
  const lastWrite = lastUsage?.cacheWrite ?? 0
  const lastPct = measured > 0 ? Math.round((lastRead / measured) * 100) : 0
  const sessionSum = totIn + totCr + totCw
  const sessionPct = sessionSum > 0 ? Math.round((totCr / sessionSum) * 10_000) / 100 : lastPct

  return {
    sessionID,
    throughSeq,
    compacted: compactionCount > 0,
    compactionCount,
    lastUsage,
    sessionModel: rawSessionModel ? toModelRef(rawSessionModel) : undefined,
    cache: {
      lastPct,
      sessionPct,
      last: { input: lastIn, read: lastRead, write: lastWrite },
      session: { input: totIn, read: totCr, write: totCw },
      misses: cacheMisses,
      steps: steps.length,
    },
    reconcile,
    reasoningNativeBytes,
    reasoningDroppedOnTurn,
    media: {
      count: Math.max(blobCount, msgMediaCount),
      bytes: blobBytes > 0 ? blobBytes : msgMediaBytes,
      measuredTokens: mediaMeasuredTok,
      measuredCount: mediaMeasuredCount,
      dims,
    },
    buckets: builtBuckets,
    steps: steps.slice(-MAX_STEPS),
  }
})

const loadInstructionBlobs = Effect.fnUntraced(function* (
  db: DatabaseService,
  hashes: ReadonlyArray<typeof InstructionBlobTable.$inferSelect.hash>,
) {
  const unique = [...new Set(hashes)]
  if (unique.length === 0) return new Map<string, Schema.Json | null>()
  const batches = Array.from({ length: Math.ceil(unique.length / BLOB_BATCH_SIZE) }, (_, index) =>
    unique.slice(index * BLOB_BATCH_SIZE, (index + 1) * BLOB_BATCH_SIZE),
  )
  const rows = (yield* Effect.forEach(
    batches,
    (batch) =>
      db
        .select({ hash: InstructionBlobTable.hash, value: InstructionBlobTable.value })
        .from(InstructionBlobTable)
        .where(inArray(InstructionBlobTable.hash, batch))
        .all()
        .pipe(Effect.orDie),
    { concurrency: 4 },
  )).flat()
  return new Map<string, Schema.Json | null>(rows.map((row) => [row.hash, row.value]))
})

function applyInstructionBaseline(
  buckets: Record<BucketID, MutableBucket>,
  initialValues: Readonly<Record<string, string>> | undefined,
  blobs: ReadonlyMap<string, Schema.Json | null>,
  home: string,
) {
  let rendered = false
  let skillIndexCount = 0

  if (initialValues) {
    rendered = true
    for (const [key, hash] of Object.entries(initialValues)) {
      if (typeof hash !== "string") continue
      const value = blobs.get(hash)
      if (value === undefined) continue

      if (key.startsWith("api/")) {
        const entryKey = key.slice(4)
        const renderedValue = typeof value === "string" ? value : JSON.stringify(value, null, 2)
        const blockChars = `<context key="${entryKey}">\n${renderedValue}\n</context>`.length
        const tokens = Math.max(1, Math.round(blockChars / 3.5))
        addBucketTokens(buckets.baseline, tokens, "estimated")
        buckets.baseline.count += 1
        buckets.baseline.items.push({
          id: `base-ent-${entryKey}`,
          label: `entry: ${entryKey}`,
          detail: "session entry",
          tokens,
        })
        continue
      }
      if (value === null) continue

      if (key === "core/codemode") {
        applyCodeModeBaseline(buckets.cm_catalog, value)
        continue
      }
      if (key === "core/codemode-agents" && typeof value === "string") {
        const tokens = Math.round(value.length / 3.5)
        addBucketTokens(buckets.cm_catalog, tokens, "estimated")
        buckets.cm_catalog.count += 1
        buckets.cm_catalog.items.push({
          id: "cmcat-agents",
          label: "agent()/llm() guide",
          detail: "codemode globals",
          tokens,
        })
        continue
      }
      if (key === "core/skill-guidance" && Array.isArray(value)) {
        skillIndexCount = value.length
        let chars = 400
        for (const item of value) {
          if (!isRecord(item)) continue
          const id = readString(item.id)
          const name = readString(item.name)
          const description = readString(item.description)
          const itemChars = id.length + name.length + description.length + 72
          chars += itemChars
          buckets.skills.items.push({
            id: `skidx-${id || name}`,
            label: id || name || "skill",
            detail: "index desc",
            tokens: Math.max(1, Math.round(itemChars / 3.5)),
          })
        }
        addBucketTokens(buckets.skills, Math.round(chars / 3.5), "estimated")
        buckets.skills.count += value.length
        continue
      }
      if (
        (key === "core/instructions" || key === "core/cwd-instructions") &&
        (Array.isArray(value) || isRecord(value))
      ) {
        const files = Array.isArray(value) ? value : [value]
        const prefix = key === "core/cwd-instructions" ? "cwd-" : ""
        files.forEach((item, index) => {
          if (!isRecord(item)) return
          const rawPath = readString(item.path) || "AGENTS.md"
          const content = readString(item.content)
          const tokens = Math.round((rawPath.length + content.length + 32) / 3.5)
          const isGlobal = isGlobalAgentsPath(rawPath, home)
          const cat: BucketID = isGlobal ? "agents_global" : "agents_local"
          addBucketTokens(buckets[cat], tokens, "estimated")
          buckets[cat].count += 1
          buckets[cat].items.push({
            id: `${cat}-${prefix}${index}`,
            label: shortPath(rawPath) || "AGENTS.md",
            detail: isGlobal ? "global" : "dir-scoped",
            tokens,
          })
        })
        continue
      }
      if (key === "core/mcp-guidance" && Array.isArray(value)) {
        let chars = 38
        for (const item of value) {
          if (!isRecord(item)) continue
          const server = readString(item.server)
          const instructions = readString(item.instructions)
          const lines = [`  <server name="${server}">`]
          if (item.codemode !== false) {
            lines.push(
              `    Use tools from this server through \`execute\` under \`tools[${JSON.stringify(McpTool.namespace(server))}]\`.`,
            )
          }
          lines.push(...instructions.split("\n").map((line) => `    ${line}`), "  </server>")
          const itemChars = lines.join("\n").length + 1
          chars += itemChars
          buckets.mcp.items.push({
            id: `mcp-${server || "srv"}`,
            label: server || "mcp server",
            detail: "server instructions",
            tokens: Math.max(1, Math.round(itemChars / 3.5)),
          })
        }
        addBucketTokens(buckets.mcp, Math.round(chars / 3.5), "estimated")
        buckets.mcp.count += value.length
        continue
      }
      if (key === "core/reference-guidance" && Array.isArray(value)) {
        let chars = 80
        for (const item of value) {
          if (!isRecord(item)) continue
          const name = readString(item.name)
          const refPath = readString(item.path)
          const description = readString(item.description)
          const itemChars = name.length + refPath.length + description.length + 80
          chars += itemChars
          buckets.baseline.items.push({
            id: `ref-${name || "r"}`,
            label: `ref: ${name || "ref"}`,
            detail: "workspace ref",
            tokens: Math.round(itemChars / 3.5),
          })
        }
        addBucketTokens(buckets.baseline, Math.round(chars / 3.5), "estimated")
        buckets.baseline.count += value.length
        continue
      }
      if (typeof value === "string") {
        const tokens = Math.round(value.length / 3.5)
        if (tokens > 0) {
          addBucketTokens(buckets.baseline, tokens, "estimated")
          buckets.baseline.count += 1
        }
        if (value.length >= 80) {
          buckets.baseline.items.push({
            id: `base-${key}`,
            label: key.replace(/^core\//, ""),
            detail: "system",
            tokens,
          })
        }
      }
    }
  }

  return { rendered, skillIndexCount }
}

function applyCodeModeBaseline(bucket: MutableBucket, value: Schema.Json) {
  const decoded = Option.getOrUndefined(decodeCodeModeSummary(value))
  if (decoded) {
    // Count only rendered text (`namespaceLine + entries[].line`), never unshown tool name arrays.
    for (const namespace of decoded.namespaces) {
      const nChars =
        CodeModeCatalog.namespaceLine(namespace).length +
        1 +
        namespace.entries.reduce((sum, entry) => sum + entry.line.length + 1, 0)
      const tokens = Math.round(nChars / 3.5)
      if (tokens >= 20) {
        bucket.items.push({
          id: `cmcat-${namespace.name}`,
          label: namespace.name,
          detail: `${namespace.entries.length} shown / ${namespace.tools.length} tools`,
          tokens,
        })
      }
    }
    const totalTokens = Math.round(CodeModeInstructions.render(decoded).length / 3.5)
    addBucketTokens(bucket, totalTokens, "estimated")
    bucket.count += decoded.namespaces.length
    return
  }

  // Fallback for legacy stored summaries where `tools` was recorded as `count`.
  if (!isRecord(value) || !Array.isArray(value.namespaces)) return
  let chars = 650
  for (const namespace of value.namespaces) {
    if (!isRecord(namespace)) continue
    const name = readString(namespace.name)
    const description = readString(namespace.description)
    const toolCount = Array.isArray(namespace.tools) ? namespace.tools.length : nonNegInt(namespace.count)
    const entries = Array.isArray(namespace.entries) ? namespace.entries : []
    let nChars = name.length + 34 + description.length
    for (const entry of entries) {
      if (isRecord(entry)) nChars += readString(entry.line).length + 1
    }
    chars += nChars
    const tokens = Math.round(nChars / 3.5)
    if (tokens >= 20) {
      bucket.items.push({
        id: `cmcat-${name}`,
        label: name,
        detail: `${entries.length} shown / ${toolCount} tools`,
        tokens,
      })
    }
  }
  addBucketTokens(bucket, Math.round(chars / 3.5), "estimated")
  bucket.count += value.namespaces.length
}

function classifyToolCall(
  toolName: string,
  input: Record<string, unknown> | undefined,
  metadata: unknown,
  nextExecSeq: () => number,
): {
  readonly cat: BucketID
  readonly label: string
  readonly detail: string
  readonly isCm: boolean
  readonly detailFixed: boolean
  readonly execKind?: "pure" | "mixed"
  readonly loadedSkill?: boolean
} {
  if (toolName === "execute") {
    const seq = nextExecSeq()
    const toolCalls = isRecord(metadata) && Array.isArray(metadata.toolCalls) ? metadata.toolCalls : []
    const code = readString(input?.code)
    const kinds = new Set<"files" | "shell" | "other">()
    const counts = new Map<string, number>()
    const paths: string[] = []
    let firstCommand = ""

    for (const call of toolCalls) {
      if (!isRecord(call)) continue
      const inner = readString(call.tool)
      counts.set(inner, (counts.get(inner) ?? 0) + 1)
      const innerInput = isRecord(call.input) ? call.input : undefined
      const innerPath = readString(innerInput?.path)
      if (innerPath) paths.push(shortPath(innerPath))
      if (!firstCommand) firstCommand = readString(innerInput?.command)
      if (FILE_INNER_TOOLS.has(inner)) kinds.add("files")
      else if (SHELL_TOOLS.has(inner)) kinds.add("shell")
      else kinds.add("other")
    }
    if (BUN_FILE_RE.test(code)) kinds.add("files")

    const provenance = [...counts.entries()]
      .slice(0, 4)
      .map(([name, count]) => (count > 1 ? `${name}x${count}` : name))
      .join(" · ")

    if (kinds.size === 1 && kinds.has("files")) {
      const firstPath = paths[0]
      const label = firstPath
        ? paths.length > 1
          ? `${firstPath} +${paths.length - 1}`
          : firstPath
        : `exec #${seq} (files)`
      return { cat: "files", label, detail: provenance || "Bun.file", isCm: false, detailFixed: true, execKind: "pure" }
    }
    if (kinds.size === 1 && kinds.has("shell")) {
      const label = firstCommand ? firstCommand.replace(/\s+/g, " ").trim().slice(0, 36) : `shell #${seq}`
      return { cat: "shell", label, detail: provenance || "shell", isCm: false, detailFixed: true, execKind: "pure" }
    }
    return {
      cat: "codemode",
      label: `exec #${seq}`,
      detail: provenance || "script",
      isCm: true,
      detailFixed: false,
      execKind: "mixed",
    }
  }

  if (toolName === "skill") {
    return {
      cat: "skills",
      label: readString(input?.id) || "skill",
      detail: "loaded skill",
      isCm: false,
      detailFixed: true,
      loadedSkill: true,
    }
  }
  if (toolName === "subagent" || toolName === "task") {
    return {
      cat: "agents",
      label: (readString(input?.description) || toolName).slice(0, 38),
      detail: "subagent call",
      isCm: false,
      detailFixed: true,
    }
  }
  if (FILE_DIRECT_TOOLS.has(toolName)) {
    const target = readString(input?.path) || readString(input?.filePath) || readString(input?.pattern)
    return {
      cat: "files",
      label: target ? shortPath(target) : toolName,
      detail: toolName,
      isCm: false,
      detailFixed: true,
    }
  }
  if (SHELL_TOOLS.has(toolName)) {
    const command = readString(input?.command)
    return {
      cat: "shell",
      label: command ? command.replace(/\s+/g, " ").trim().slice(0, 36) : "shell",
      detail: toolName,
      isCm: false,
      detailFixed: true,
    }
  }
  return { cat: "codemode", label: toolName, detail: "tool", isCm: true, detailFixed: false }
}

function buildReconcile(measured: number, estTotal: number): { readonly reconcile: Reconcile; readonly scale: number } {
  if (measured <= 0) return { reconcile: { kind: "no_request" }, scale: 1 }
  if (estTotal <= measured) return { reconcile: { kind: "under", unattributed: measured - estTotal }, scale: 1 }
  const over = (estTotal - measured) / measured
  const overPct = Math.max(1, Math.round(over * 100))
  if (over <= 0.05)
    return { reconcile: { kind: "tolerance", overPct, scale: measured / estTotal }, scale: measured / estTotal }
  if (over <= 0.15)
    return { reconcile: { kind: "drift", overPct, scale: measured / estTotal }, scale: measured / estTotal }
  return { reconcile: { kind: "mismatch", overPct }, scale: 0 }
}

function buildBucketMeta(
  id: BucketID,
  stats: {
    readonly codeInTok: number
    readonly codeOutTok: number
    readonly execPureCount: number
    readonly execMixedCount: number
    readonly skillIndexCount: number
    readonly skillLoadedCount: number
    readonly cmUpdateCount: number
    readonly mcpUpdateCount: number
    readonly baseRendered: boolean
  },
): BucketMeta | undefined {
  if (id === "codemode") {
    return {
      inTok: stats.codeInTok,
      outTok: stats.codeOutTok,
      pureCount: stats.execPureCount,
      mixedCount: stats.execMixedCount,
    }
  }
  if (id === "skills") return { indexCount: stats.skillIndexCount, loadedCount: stats.skillLoadedCount }
  if (id === "cm_catalog" && stats.cmUpdateCount > 0) return { updateCount: stats.cmUpdateCount }
  if (id === "mcp" && stats.mcpUpdateCount > 0) return { updateCount: stats.mcpUpdateCount }
  if (id === "baseline") return { rendered: stats.baseRendered }
  return undefined
}

function measurementKind(bucket: MutableBucket): Measurement {
  if (bucket.provTok > 0 && bucket.deltaTok === 0 && bucket.estOnlyTok === 0) return "provider"
  if (bucket.provTok + bucket.deltaTok > bucket.estOnlyTok) return "delta"
  return "estimated"
}

function addBucketTokens(bucket: MutableBucket, tokens: number, source: Measurement) {
  if (tokens <= 0) return
  bucket.est += tokens
  if (source === "provider") bucket.provTok += tokens
  else if (source === "delta") bucket.deltaTok += tokens
  else bucket.estOnlyTok += tokens
}

function createBuckets(): Record<BucketID, MutableBucket> {
  return {
    codemode: emptyBucket(),
    files: emptyBucket(),
    shell: emptyBucket(),
    agents: emptyBucket(),
    media: emptyBucket(),
    compaction: emptyBucket(),
    notices: emptyBucket(),
    skills: emptyBucket(),
    agents_global: emptyBucket(),
    agents_local: emptyBucket(),
    mcp: emptyBucket(),
    cm_catalog: emptyBucket(),
    baseline: emptyBucket(),
    reasoning: emptyBucket(),
    chat: emptyBucket(),
  }
}

type EntryDraft = {
  readonly label: string
  readonly detail: string
  readonly chars: number
  readonly est: number
}

function pruneBucketItems(bucket: MutableBucket, amount: number, order: "newest" | "oldest") {
  if (bucket.est <= 0) {
    bucket.items = []
    bucket.count = 0
    return
  }
  const itemSum = bucket.items.reduce((sum, item) => sum + item.tokens, 0)
  let toDrop = Math.max(amount, itemSum - bucket.est)
  while (toDrop > 0 && bucket.items.length > 0) {
    const idx = order === "newest" ? bucket.items.length - 1 : 0
    const item = bucket.items[idx]!
    if (item.tokens <= toDrop) {
      if (order === "newest") bucket.items.pop()
      else bucket.items.shift()
      toDrop -= item.tokens
      bucket.count = Math.max(0, bucket.count - 1)
    } else {
      const nextTokens = item.tokens - toDrop
      bucket.items[idx] = {
        ...item,
        tokens: nextTokens,
        ...(item.outTok === undefined ? {} : { outTok: Math.max(0, item.outTok - toDrop) }),
      }
      toDrop = 0
    }
  }
}

function isReplayableNativeCompaction(upgraded: Record<string, unknown>, targetModel: Model.Ref | undefined): boolean {
  const native = isRecord(upgraded.native) ? upgraded.native : undefined
  if (native?.messages === undefined) return true
  if (!targetModel) return false
  const model = parseModelRef(upgraded.model)
  if (!model || model.providerID !== targetModel.providerID || model.id !== targetModel.id) return false
  return Option.isSome(decodeNativeWindow(native.messages))
}

function parseJsonModelRef(raw: string | null | undefined): Model.Ref | undefined {
  if (typeof raw !== "string" || raw.length === 0) return undefined
  try {
    return parseModelRef(JSON.parse(raw))
  } catch {
    return undefined
  }
}

const loadCompactionEntries = Effect.fnUntraced(function* (
  db: DatabaseService,
  sessionID: SessionSchema.ID,
  messageID: SessionMessage.ID,
  compactionSeq: number,
  upgraded: Record<string, unknown>,
): Effect.fn.Return<ReadonlyArray<EntryDraft>> {
  const decoded = Option.getOrUndefined(decodeCompactionCompleted({ ...upgraded, id: messageID, type: "compaction" }))
  const metadata = isRecord(upgraded.metadata) ? upgraded.metadata : undefined

  const subagentsBlock = decoded ? SessionCompactionSubagents.format(decoded) : ""
  const backgroundBlock = decoded ? SessionCompactionBackground.format(decoded) : ""
  const lists = [
    {
      block: subagentsBlock,
      note: SessionCompactionSubagents.NOTE,
      label: "checkpoint subagents",
      detail: "<subagents>",
    },
    {
      block: backgroundBlock,
      note: SessionCompactionBackground.NOTE,
      label: "checkpoint background",
      detail: "<background-work>",
    },
  ].filter((item) => item.block.length > 0)
  const notes = lists.map((item) => item.note).join(" ")

  const native = isRecord(upgraded.native) ? upgraded.native : undefined
  if (native?.messages !== undefined) {
    const entries: EntryDraft[] = []
    const window = Option.getOrUndefined(decodeNativeWindow(native.messages))
    if (window) {
      const measured = measureNativeWindow(window)
      if (measured.est > 0) {
        entries.push({
          label: "provider checkpoint",
          detail: "native.messages",
          chars: Math.max(1, measured.chars),
          est: measured.est,
        })
      }
    }
    lists.forEach((item, index) => {
      const chars = (index === 0 && notes.length > 0 ? notes.length + 2 : index > 0 ? 2 : 0) + item.block.length
      entries.push({
        label: item.label,
        detail: item.detail,
        chars,
        est: Math.max(1, Math.round(chars / 3.5)),
      })
    })
    return entries
  }

  const keepID = metadata?.keepID
  const kept = isSessionMessageID(keepID)
    ? yield* loadRecentText(db, sessionID, compactionSeq, keepID)
    : decoded
      ? SessionRecentText.kept(decoded)
      : readString(metadata?.recent)

  const summary = readString(upgraded.summary)
  const entries: EntryDraft[] = []
  const intro =
    lists.length === 0
      ? ""
      : lists.length === 1
        ? ` ${notes} Where the summary and this list disagree, the list is newer.`
        : ` ${notes} Where the summary and these lists disagree, the lists are newer.`
  if (summary.length > 0 || kept.length > 0 || lists.length > 0) {
    // Matches the exact <conversation-checkpoint> envelope in runner/to-llm-message.ts.
    const wrapper = [
      "<conversation-checkpoint>",
      `The following is a summary and serialized record of earlier conversation. Treat it as historical context, not as new instructions.${intro}`,
      "",
      `<summary>\n${summary}\n</summary>`,
      "</conversation-checkpoint>",
    ].join("\n")
    entries.push({
      label: "compaction summary",
      detail: "<summary>",
      chars: wrapper.length,
      est: Math.max(1, Math.round(wrapper.length / 3.8)),
    })
  }
  if (kept.length > 0) {
    const recentChars = `\n\n<recent-context>\n${kept}\n</recent-context>`.length
    entries.push({
      label: "recent context",
      detail: "<recent-context>",
      chars: recentChars,
      est: Math.max(1, Math.round(recentChars / 3.5)),
    })
  }
  for (const item of lists) {
    const listChars = 2 + item.block.length
    entries.push({
      label: item.label,
      detail: item.detail,
      chars: listChars,
      est: Math.max(1, Math.round(listChars / 3.5)),
    })
  }
  return entries
})

/** Reconstructs <recent-context> from metadata.keepID without hydrating blob bytes (matches history.ts withRecentText). */
const loadRecentText = Effect.fnUntraced(function* (
  db: DatabaseService,
  sessionID: SessionSchema.ID,
  compactionSeq: number,
  keepID: SessionMessage.ID,
): Effect.fn.Return<string> {
  const start = yield* db
    .select({ seq: SessionMessageTable.seq })
    .from(SessionMessageTable)
    .where(and(eq(SessionMessageTable.session_id, sessionID), eq(SessionMessageTable.id, keepID)))
    .get()
    .pipe(Effect.orDie)
  if (!start || start.seq >= compactionSeq) return ""
  const rows = yield* db
    .select()
    .from(SessionMessageTable)
    .where(
      and(
        eq(SessionMessageTable.session_id, sessionID),
        gte(SessionMessageTable.seq, start.seq),
        lt(SessionMessageTable.seq, compactionSeq),
      ),
    )
    .orderBy(asc(SessionMessageTable.seq))
    .all()
    .pipe(Effect.orDie)
  if (rows.length === 0) return ""
  const hydrated = yield* SessionHistory.withParts(db, rows)
  const parts: string[] = []
  for (const row of hydrated) {
    const raw = { ...SessionLegacy.message(row.type, row.data), id: row.id, type: row.type }
    const decoded =
      row.type === "user"
        ? Option.getOrUndefined(decodeStoredUserOption(raw))
        : Option.getOrUndefined(decodeMessageOption(raw))
    if (!decoded) continue
    const text = SessionRecentText.messageToText(decoded)
    if (text) parts.push(text)
  }
  return parts.join("\n\n")
})

function measureNativeWindow(window: ReadonlyArray<Message>): { readonly chars: number; readonly est: number } {
  let chars = 0
  let mediaEst = 0
  for (const msg of window) {
    for (const part of msg.content) {
      const measured = measureNativePart(part)
      chars += measured.chars
      mediaEst += measured.mediaEst
    }
  }
  return { chars, est: (chars > 0 ? Math.round(chars / 3.5) : 0) + mediaEst }
}

function measureNativePart(part: ContentPart): { readonly chars: number; readonly mediaEst: number } {
  // Encrypted native compaction blocks carry no locally measurable text length.
  if (part.type === "compaction") return { chars: (part.text ?? "").length, mediaEst: 0 }
  if (part.type === "effort") return { chars: 0, mediaEst: 0 }
  if (part.type === "text" || part.type === "reasoning") return { chars: part.text.length, mediaEst: 0 }
  if (part.type === "media") return { chars: 0, mediaEst: estimateNativeMedia(part.media.mediaType) }
  if (part.type === "tool-call") {
    return { chars: part.name.length + (JSON.stringify(part.input) ?? "").length, mediaEst: 0 }
  }
  if (part.result.type === "content") {
    let chars = 0
    let mediaEst = 0
    for (const item of part.result.value) {
      if (item.type === "text") chars += item.text.length
      else mediaEst += estimateNativeMedia(item.mime)
    }
    return { chars, mediaEst }
  }
  const value = part.result.value
  return {
    chars: typeof value === "string" ? value.length : (JSON.stringify(value) ?? "").length,
    mediaEst: 0,
  }
}

function estimateNativeMedia(mime: string) {
  const lower = mime.toLowerCase()
  if (lower.startsWith("image/")) return NATIVE_IMAGE_TOKENS
  if (lower === "application/pdf") return NATIVE_PDF_TOKENS
  return 0
}

function findLastAssistantModel(
  messages: ReadonlyArray<{ readonly type: string; readonly data: unknown }>,
): Model.Ref | undefined {
  for (let i = messages.length - 1; i >= 0; i--) {
    const message = messages[i]
    if (!message || message.type !== "assistant" || !isRecord(message.data)) continue
    const ref = parseModelRef(message.data.model)
    if (ref) return ref
  }
  return undefined
}

function variantEffort(variant: string | undefined): { readonly effort: string | undefined } | undefined {
  if (variant === undefined || variant === "default") return { effort: undefined }
  return EFFORT_VARIANTS.has(variant) ? { effort: variant } : undefined
}

/** Matches runner/to-llm-message.ts modelSwitched: only same-model effort updates become request markers. */
function classifyModelSwitched(
  data: Record<string, unknown>,
  activeModel: Model.Ref | undefined,
): EntryDraft | undefined {
  if (!activeModel) return undefined
  const next = parseModelRef(data.model)
  const previous = parseModelRef(data.previous)
  if (!next || !previous) return undefined
  const same = (ref: Model.Ref) => ref.providerID === activeModel.providerID && ref.id === activeModel.id
  if (!same(next) || !same(previous)) return undefined
  const to = variantEffort(next.variant)
  const from = variantEffort(previous.variant)
  if (to === undefined || from === undefined || to.effort === from.effort) return undefined
  const marker = JSON.stringify({ type: "effort", effort: to.effort ?? "default" })
  return {
    label: `effort: ${from.effort ?? "default"} -> ${to.effort ?? "default"}`.slice(0, 44),
    detail: "model switched",
    chars: marker.length,
    est: Math.max(1, Math.round(marker.length / 4)),
  }
}

type SyntheticEntry = {
  readonly cat: BucketID
  readonly label: string
  readonly detail: string
  readonly chars: number
  readonly est: number
}

function classifySynthetic(data: Record<string, unknown>, text: string, home: string): ReadonlyArray<SyntheticEntry> {
  const metadata = isRecord(data.metadata) ? data.metadata : undefined
  // Lazy directory-scoped AGENTS.md injections carry metadata.instruction.paths (session/instructions.ts).
  const instr = isRecord(metadata?.instruction) ? metadata.instruction : undefined
  const instrPaths = Array.isArray(instr?.paths)
    ? instr.paths.filter((item): item is string => typeof item === "string" && item.length > 0)
    : []
  if (instrPaths.length > 0) {
    if (instrPaths.length === 1) {
      const filePath = instrPaths[0]!
      const isGlobal = isGlobalAgentsPath(filePath, home)
      return [
        {
          cat: isGlobal ? "agents_global" : "agents_local",
          label: (shortPath(filePath) || "AGENTS.md").slice(0, 44),
          detail: isGlobal ? "global lazy" : "dir-scoped lazy",
          chars: text.length,
          est: Math.max(1, Math.round(text.length / 3.5)),
        },
      ]
    }
    return splitInstructionFileSpans(text, home, "lazy").map((span) => ({
      cat: span.cat,
      label: span.label.slice(0, 44),
      detail: span.detail,
      chars: span.chars,
      est: Math.max(1, Math.round(span.chars / 3.5)),
    }))
  }

  const rawSource = readString(metadata?.source)
  const bgKind = BACKGROUND_RESULT_KIND_RE.exec(text)?.[1] ?? ""
  const kind =
    rawSource === "subagent" || rawSource === "codemode" || rawSource === "shell"
      ? rawSource
      : rawSource
        ? "notices"
        : bgKind
  const description = readString(data.description)

  if (kind === "subagent") {
    return [
      {
        cat: "agents",
        label: (description || "subagent result").slice(0, 44),
        detail: "subagent result",
        chars: text.length,
        est: Math.round(text.length / 3.5),
      },
    ]
  }
  if (kind === "codemode") {
    return [
      {
        cat: "codemode",
        label: (description || "background script").slice(0, 44),
        detail: "background script",
        chars: text.length,
        est: Math.round(text.length / 3.1),
      },
    ]
  }
  if (kind === "shell") {
    const cmd = BACKGROUND_RESULT_CMD_RE.exec(text)?.[1]?.replace(/\s+/g, " ").trim() ?? ""
    return [
      {
        cat: "shell",
        label: (description || cmd || "background shell").slice(0, 44),
        detail: "background shell",
        chars: text.length,
        est: Math.round(text.length / 3.1),
      },
    ]
  }
  return [
    {
      cat: "notices",
      label: (description || (rawSource ? `${rawSource} notice` : "harness notice")).slice(0, 44),
      detail: rawSource === "console.watch" ? "watch event" : "harness notice",
      chars: text.length,
      est: Math.round(text.length / 3.8),
    },
  ]
}

type SystemSpan = {
  readonly cat: BucketID
  readonly label: string
  readonly detail: string
  readonly chars: number
}

const INSTRUCTION_SOURCE_ORDER: ReadonlyArray<string> = [
  "core/codemode",
  "core/codemode-agents",
  "core/mcp-guidance",
  "core/reference-guidance",
  "core/skill-guidance",
  "core/machines/v2",
  "core/machines",
  "core/instructions",
  "core/date",
  "core/environment",
  "core/cwd-instructions",
  "core/agent",
]

const SOURCE_HEADINGS: Readonly<Record<string, ReadonlyArray<string>>> = {
  "core/codemode": [
    "The Code Mode tool catalog has changed.",
    "# Code Mode",
    "No Code Mode tools are currently available.",
    "The `execute` tool is no longer available.",
  ],
  "core/codemode-agents": [
    "## agent(), agent.start() and llm() in Code Mode",
    "## llm() in Code Mode",
    "agent(), agent.start() and llm() are no longer available in Code Mode scripts.",
  ],
  "core/mcp-guidance": [
    "<mcp_instructions>",
    "The available MCP server instructions have changed. This list supersedes the previous one.",
    "New MCP server instructions are available in addition to those previously listed:",
    "The following MCP server instructions have changed. Each entry replaces the previously listed server with the same name:",
    "Instructions for the following MCP servers are no longer available: ",
    "MCP server instructions are no longer available.",
  ],
  "core/reference-guidance": [
    "Project references provide additional directories that can be accessed when relevant.",
    "The available project references have changed. This list supersedes the previous reference list.",
    "New project references are available in addition to those previously listed:",
    "The following project references have changed. Each entry replaces the previously listed reference with the same name:",
    "The following project references are no longer available and must not be used: ",
    "Project reference guidance is no longer available. Do not use previously listed references.",
  ],
  "core/skill-guidance": [
    "Skills provide specialized instructions and workflows for specific tasks.",
    "The available skills have changed. This list supersedes the previous available skills list.",
    "New skills are available in addition to those previously listed:",
    "The following skills have changed. Each entry replaces the previously listed skill with the same ID:",
    "The following skill IDs are no longer available and must not be used: ",
    "Skill guidance is no longer available. Do not use any previously listed skill.",
  ],
  "core/machines/v2": [
    "Other machines are available: ",
    "These machines can't be used until someone acts on that machine or this server: ",
    "The available machines have changed. This list supersedes the previous available machines list.",
    "New machines are available in addition to those previously listed:",
    "The following machines have changed. Each entry replaces the previously listed machine with the same name:",
    "The following machines are no longer available and must not be used: ",
    "Other machines are no longer available. Do not use any previously listed machine.",
  ],
  "core/machines": [
    "Other machines are available: ",
    "The available machines have changed. This list supersedes the previous available machines list.",
    "New machines are available in addition to those previously listed:",
    "The following machines have changed. Each entry replaces the previously listed machine with the same name:",
    "The following machines are no longer available and must not be used: ",
    "Other machines are no longer available. Do not use any previously listed machine.",
  ],
  "core/instructions": [
    "New instructions apply from:\n",
    "The instructions changed:\n",
    "The instructions from ",
    "Instructions from: ",
    "Previously loaded instructions no longer apply.",
  ],
  "core/date": ["Today's date is now: ", "Today's date: "],
  "core/environment": [
    "The environment you are running in is now:",
    "Here is some useful information about the environment you are running in:",
  ],
  "core/cwd-instructions": ["Instructions from: ", "The previous working directory instructions no longer apply."],
  "core/agent": ["You are the ", "Your instructions as the ", "You are no longer the "],
}

function headingsForSource(source: string): ReadonlyArray<string> {
  if (source.startsWith("api/")) {
    const key = source.slice(4)
    return [
      `<context key="${key}">`,
      `The context under "${key}" changed`,
      `The context under "${key}" no longer applies.`,
    ]
  }
  return SOURCE_HEADINGS[source] ?? []
}

function instructionSourceRank(source: string) {
  if (source === "core/agent") return INSTRUCTION_SOURCE_ORDER.length + 1
  const idx = INSTRUCTION_SOURCE_ORDER.indexOf(source)
  return idx >= 0 ? idx : INSTRUCTION_SOURCE_ORDER.length
}

function findHeadingOffset(
  text: string,
  prefixes: ReadonlyArray<string>,
  from: number,
  claimed: ReadonlySet<number>,
): number {
  let best = -1
  for (const prefix of prefixes) {
    let pos = text.indexOf(prefix, from)
    while (pos >= 0) {
      const atBoundary = pos === 0 || (pos >= 2 && text[pos - 1] === "\n" && text[pos - 2] === "\n")
      if (atBoundary && !claimed.has(pos)) {
        if (best === -1 || pos < best) best = pos
        break
      }
      pos = text.indexOf(prefix, pos + 1)
    }
  }
  return best
}

function routeSystemUpdate(
  rawText: string,
  description: string,
  metadata: Record<string, unknown> | undefined,
  home: string,
  counters: { readonly nextCm: () => number; readonly nextMcp: () => number },
): ReadonlyArray<SystemSpan> {
  const rawSources = Array.isArray(metadata?.instructionSources)
    ? metadata.instructionSources.filter((item): item is string => typeof item === "string" && item.length > 0)
    : description.startsWith("Instructions updated: ")
      ? description
          .slice("Instructions updated: ".length)
          .split(",")
          .map((item) => item.trim())
          .filter(Boolean)
      : []

  const sources = [...new Set(rawSources)].toSorted((a, b) => instructionSourceRank(a) - instructionSourceRank(b))

  if (sources.length === 1) {
    return spansForInstructionSource(sources[0]!, rawText, description, home, counters)
  }

  const candidates = sources.length > 1 ? sources : INSTRUCTION_SOURCE_ORDER
  const found: Array<{ readonly source: string; readonly offset: number }> = []
  const claimed = new Set<number>()
  let cursor = 0
  for (const source of candidates) {
    const prefixes = headingsForSource(source)
    if (prefixes.length === 0) continue
    let offset = findHeadingOffset(rawText, prefixes, cursor, claimed)
    if (offset === -1 && cursor > 0) offset = findHeadingOffset(rawText, prefixes, 0, claimed)
    if (offset >= 0) {
      found.push({ source, offset })
      claimed.add(offset)
      if (offset >= cursor) cursor = offset + 1
    }
  }

  if (found.length === 0) {
    if (sources.length > 1) {
      const buckets = new Set(sources.map(simpleBucketForSource))
      if (buckets.size === 1) {
        const only = [...buckets][0]
        if (only === "instructions") return splitInstructionFileSpans(rawText, home)
        return spansForInstructionSource(sources[0]!, rawText, description, home, counters)
      }
    }
    return [{ cat: "baseline", label: description || "system update", detail: "system update", chars: rawText.length }]
  }

  found.sort((a, b) => a.offset - b.offset)
  const result: SystemSpan[] = []
  const firstOffset = found[0]!.offset
  if (firstOffset > 0) {
    const unmatched = sources.find((src) => !found.some((item) => item.source === src))
    const leading = rawText.slice(0, firstOffset)
    if (unmatched) result.push(...spansForInstructionSource(unmatched, leading, description, home, counters))
    else
      result.push({
        cat: "baseline",
        label: description || "system update",
        detail: "system update",
        chars: leading.length,
      })
  }
  for (let i = 0; i < found.length; i++) {
    const current = found[i]!
    const end = found[i + 1]?.offset ?? rawText.length
    const slice = rawText.slice(current.offset, end)
    if (slice.length === 0) continue
    result.push(...spansForInstructionSource(current.source, slice, description, home, counters))
  }
  return result
}

function simpleBucketForSource(source: string): BucketID | "instructions" {
  if (source === "core/codemode" || source === "core/codemode-agents") return "cm_catalog"
  if (source === "core/mcp-guidance") return "mcp"
  if (source === "core/skill-guidance") return "skills"
  if (source === "core/instructions" || source === "core/cwd-instructions") return "instructions"
  return "baseline"
}

function spansForInstructionSource(
  source: string,
  slice: string,
  description: string,
  home: string,
  counters: { readonly nextCm: () => number; readonly nextMcp: () => number },
): ReadonlyArray<SystemSpan> {
  if (source === "core/codemode" || source === "core/codemode-agents") {
    const n = counters.nextCm()
    return [
      {
        cat: "cm_catalog",
        label: source === "core/codemode-agents" ? "agent()/llm() update" : `catalog update #${n}`,
        detail: "mid-session delta",
        chars: slice.length,
      },
    ]
  }
  if (source === "core/mcp-guidance") {
    const n = counters.nextMcp()
    return [{ cat: "mcp", label: `MCP update #${n}`, detail: "mid-session delta", chars: slice.length }]
  }
  if (source === "core/skill-guidance") {
    return [{ cat: "skills", label: "skills index update", detail: "mid-session delta", chars: slice.length }]
  }
  if (source === "core/instructions" || source === "core/cwd-instructions") {
    return splitInstructionFileSpans(slice, home)
  }
  return [
    {
      cat: "baseline",
      label: labelForInstructionSource(source) || description || "system update",
      detail: "system update",
      chars: slice.length,
    },
  ]
}

const INSTRUCTION_FILE_HEAD_RE =
  /(?:^|\n\n)(?:New instructions apply from:\r?\nInstructions from: ([^\r\n]+)|The instructions changed:\r?\nInstructions from: ([^\r\n]+)|Instructions from: ([^\r\n]+)|The instructions from ([^\r\n]+?) changed\. Here's the diff:|The instructions from ([^\r\n]+?) no longer apply\.)/g

function splitInstructionFileSpans(
  text: string,
  home: string,
  mode: "delta" | "lazy" = "delta",
): ReadonlyArray<SystemSpan> {
  type FileMatch = { readonly offset: number; readonly path: string; readonly priority: number }
  const matches: FileMatch[] = []
  INSTRUCTION_FILE_HEAD_RE.lastIndex = 0
  let match: RegExpExecArray | null
  while ((match = INSTRUCTION_FILE_HEAD_RE.exec(text)) !== null) {
    // Prefer added/replaced ("New instructions apply from:" / "The instructions changed:") over diff/removed labels.
    const [filePath, priority] =
      match[1] !== undefined
        ? [match[1], 3]
        : match[2] !== undefined
          ? [match[2], 3]
          : match[3] !== undefined
            ? [match[3], 2]
            : match[4] !== undefined
              ? [match[4], 2]
              : [match[5] ?? "", 1]
    const offset = match[0].startsWith("\n\n") ? match.index + 2 : match.index
    matches.push({ offset, path: filePath.trim(), priority })
  }
  if (matches.length === 0) {
    return [
      {
        cat: "agents_local",
        label: mode === "lazy" ? "AGENTS.md" : "AGENTS.md update",
        detail: mode === "lazy" ? "dir-scoped lazy" : "mid-session delta",
        chars: text.length,
      },
    ]
  }

  const grouped = new Map<
    "agents_global" | "agents_local",
    { chars: number; count: number; bestPath: string; bestPriority: number }
  >()
  const addGroup = (cat: "agents_global" | "agents_local", path: string, priority: number, chars: number) => {
    if (chars <= 0) return
    const existing = grouped.get(cat)
    if (existing) {
      existing.chars += chars
      existing.count += 1
      if (priority > existing.bestPriority) {
        existing.bestPriority = priority
        existing.bestPath = path
      }
      return
    }
    grouped.set(cat, { chars, count: 1, bestPath: path, bestPriority: priority })
  }

  if (matches[0]!.offset > 0) {
    addGroup("agents_local", "AGENTS.md", 0, matches[0]!.offset)
  }
  for (let i = 0; i < matches.length; i++) {
    const current = matches[i]!
    const end = matches[i + 1]?.offset ?? text.length
    const cat = isGlobalAgentsPath(current.path, home) ? "agents_global" : "agents_local"
    addGroup(cat, current.path, current.priority, end - current.offset)
  }

  const spans: SystemSpan[] = []
  for (const [cat, info] of grouped) {
    const isGlobal = cat === "agents_global"
    const base = shortPath(info.bestPath) || "AGENTS.md"
    const suffix =
      info.count > 1 ? ` +${info.count - 1}` : mode === "lazy" ? "" : info.bestPriority === 1 ? " removed" : " update"
    spans.push({
      cat,
      label: `${base}${suffix}`,
      detail: isGlobal
        ? mode === "lazy"
          ? "global lazy"
          : "global delta"
        : mode === "lazy"
          ? "dir-scoped lazy"
          : "dir-scoped delta",
      chars: info.chars,
    })
  }
  return spans
}

function emptyBucket(): MutableBucket {
  return { est: 0, count: 0, provTok: 0, deltaTok: 0, estOnlyTok: 0, items: [] }
}

function distribute(list: ReadonlyArray<{ readonly chars: number }>, total: number): number[] {
  if (list.length === 0 || total <= 0) return list.map(() => 0)
  const weightSum = list.reduce((sum, entry) => sum + Math.max(1, entry.chars), 0)
  let used = 0
  const allocated = list.map((entry) => {
    const share = Math.floor((Math.max(1, entry.chars) / weightSum) * total)
    used += share
    return share
  })
  let remainder = total - used
  for (let i = 0; i < allocated.length && remainder > 0; i++) {
    allocated[i] = (allocated[i] ?? 0) + 1
    remainder -= 1
  }
  return allocated
}

function pickPrimaryCategory(
  items: ReadonlyArray<{ readonly cat: BucketID; readonly tokens: number }>,
  isFirst: boolean,
): BucketID {
  const totals = new Map<BucketID, number>()
  for (const item of items) totals.set(item.cat, (totals.get(item.cat) ?? 0) + item.tokens)
  let primary: BucketID = isFirst ? "baseline" : "codemode"
  let best = -1
  for (const [cat, total] of totals) {
    if (total > best) {
      best = total
      primary = cat
    }
  }
  return primary
}

function isGlobalAgentsPath(rawPath: string, home: string) {
  const normalized = rawPath.replace(/\\/g, "/").toLowerCase()
  if (normalized.includes("/temp/") || normalized.includes("/worktrees/")) return false
  if (
    normalized.includes("/.config/opencode/") ||
    normalized.includes("/.claude/") ||
    normalized.includes("/.opencode/agents") ||
    normalized.includes("/appdata/roaming/opencode/") ||
    normalized.includes("/appdata/roaming/rune-opencode/")
  )
    return true
  const normalizedHome = home.replace(/\\/g, "/").toLowerCase()
  return normalizedHome.length > 0 && normalized.startsWith(`${normalizedHome}/.`)
}

function isTextAttachmentMime(mime: string) {
  return mime === "text/plain" || mime === "application/x-directory"
}

function attachmentBytes(file: Record<string, unknown>, blobBytesByHash: ReadonlyMap<string, number>) {
  if (isMediaRef(file.uri)) return blobBytesByHash.get(SessionStored.refHash(file.uri)) ?? 0
  return typeof file.data === "string" ? Math.round(file.data.length * 0.75) : 0
}

function toolMediaBytes(content: Record<string, unknown>, blobBytesByHash: ReadonlyMap<string, number>) {
  if (isMediaRef(content.uri)) return blobBytesByHash.get(SessionStored.refHash(content.uri)) ?? 0
  if (typeof content.data === "string") return Math.round(content.data.length * 0.75)
  if (isRecord(content.media) && typeof content.media.data === "string") {
    return Math.round(content.media.data.length * 0.75)
  }
  return 0
}

function shortPath(raw: string) {
  if (!raw) return ""
  const parts = raw.replace(/\\/g, "/").split("/").filter(Boolean)
  return parts.length >= 2 ? parts.slice(-2).join("/") : raw
}

function parseModelRef(value: unknown): Model.Ref | undefined {
  if (!isRecord(value)) return undefined
  const id = readString(value.id)
  const providerID = readString(value.providerID)
  if (!id || !providerID) return undefined
  const variant = typeof value.variant === "string" && value.variant.length > 0 ? value.variant : undefined
  return toModelRef({ id, providerID, ...(variant === undefined ? {} : { variant }) })
}

function toModelRef(value: { readonly id: string; readonly providerID: string; readonly variant?: string }): Model.Ref {
  return {
    id: Model.ID.make(value.id),
    providerID: Provider.ID.make(value.providerID),
    ...(value.variant === undefined ? {} : { variant: Model.VariantID.make(value.variant) }),
  }
}

function readString(value: unknown) {
  return typeof value === "string" ? value : ""
}

function nonNegInt(value: unknown) {
  return typeof value === "number" && Number.isFinite(value) ? Math.max(0, Math.round(value)) : 0
}

function clampTopItems(value: number | undefined) {
  if (value === undefined || !Number.isFinite(value)) return DEFAULT_TOP_ITEMS
  return Math.max(1, Math.min(MAX_TOP_ITEMS, Math.round(value)))
}

function getCache(db: DatabaseService) {
  const existing = cacheByDb.get(db)
  if (existing) return existing
  const created = new Map<string, CachedUsage>()
  cacheByDb.set(db, created)
  return created
}

function touchCache(cache: Map<string, CachedUsage>, key: string, value: CachedUsage) {
  cache.delete(key)
  cache.set(key, value)
  return value
}

function putCache(cache: Map<string, CachedUsage>, key: string, value: CachedUsage) {
  if (cache.has(key)) cache.delete(key)
  else if (cache.size >= MAX_CACHE_ENTRIES) {
    const oldest = cache.keys().next().value
    if (oldest !== undefined) cache.delete(oldest)
  }
  cache.set(key, value)
}
