export * as SessionContextUsage from "./context-usage.js"

import type { ContentPart } from "@opencode/ai/effect"
import type { Entry } from "@opencode/schema/config"
import { Provider } from "@opencode/schema/provider"
import type {
  Bucket,
  BucketID,
  BucketItem,
  BucketMeta,
  Info,
  ItemRef,
  Measurement,
  MediaDim,
  RawInfo,
  RawPart,
  RawRole,
  Reconcile,
  Step,
} from "@opencode/schema/session-context-usage"
import { Global } from "@opencode/util/global"
import { and, desc, eq, sql } from "drizzle-orm"
import { Effect, Option, Schema } from "effect"
import { CodeModeCatalog } from "../codemode/catalog.js"
import { CodeModeInstructions } from "../codemode/instructions.js"
import { Config } from "../config.js"
import { Database } from "../database/database.js"
import { EventSequenceTable } from "../event/sql.js"
import { McpInstructions } from "../mcp/instructions.js"
import { Model } from "../model.js"
import { ReferenceInstructions } from "../reference/instructions.js"
import { SkillInstructions } from "../skill/instructions.js"
import type { SessionBlob } from "./blob.js"
import { SessionCompaction } from "./compaction.js"
import {
  type GlobalPaths,
  classifySynthetic,
  classifyToolCall,
  cleanReasoningLabel,
  describeKeptMessage,
  estimateTokens,
  routeSystemUpdate,
  shortPath,
  snippet,
} from "./context-usage-classify.js"
import { type DetailedPrompt, resolvePrompt, toPromptSummary } from "./context-usage-prompt.js"
import { SessionErrors } from "./error.js"
import { SessionHistory } from "./history.js"
import { InstructionState } from "./instruction-state.js"
import type { SessionMessage } from "./message.js"
import { SessionRecentText } from "./recent-text.js"
import {
  attachmentLocation,
  compactionLists,
  dedupeUserFiles,
  formatCompactionSummary,
  formatDirectoryAttachment,
  formatLocationSwitched,
  formatShell,
  formatTextAttachment,
  imageMimes,
  isTextAttachmentMime,
  modelSwitched,
  selectAssistantItems,
} from "./runner/to-llm-message.js"
import type { SessionSchema } from "./schema.js"
import { InstructionStateTable, SessionMessageTable, SessionPartTable, SessionTable } from "./sql.js"
import { SessionStored } from "./stored.js"

type DatabaseService = Database.Interface["db"]
export interface Input {
  readonly sessionID: SessionSchema.ID
  readonly topItems?: number | undefined
  readonly includeText?: boolean | undefined
}
export interface RawInput {
  readonly sessionID: SessionSchema.ID
  readonly includePrompt?: boolean | undefined
}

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
const isMediaRef = Schema.is(SessionStored.Ref)
const decodeNative = Schema.decodeUnknownOption(SessionHistory.NativeWindow)
const decodeModelRef = Schema.decodeUnknownOption(Schema.fromJsonString(Model.Ref))
const decodeCM = Schema.decodeUnknownOption(CodeModeInstructions.codec)
const decodeMcp = Schema.decodeUnknownOption(McpInstructions.codec)
const decodeSkill = Schema.decodeUnknownOption(SkillInstructions.codec)
const decodeRef = Schema.decodeUnknownOption(ReferenceInstructions.codec)

type PartItem = {
  readonly kind: "part"
  readonly wire: string
  readonly role: RawRole
  readonly cat: BucketID
  readonly label: string
  readonly detail: string
  readonly chars: number
  readonly est: number
  readonly gid: string
  readonly isModelOutput: boolean
  readonly isCm?: boolean
  readonly detailFixed?: boolean
  readonly meta?: string
  readonly ref?: ItemRef
  readonly rawTokens?: number
  readonly skipRaw?: boolean
  readonly skipUsage?: boolean
}
type StepEvent = {
  readonly kind: "step"
  readonly messageID: SessionMessage.ID
  readonly prompt: number
  readonly input: number
  readonly cacheRead: number
  readonly cacheWrite: number
  readonly output: number
  readonly reasoning: number
  readonly model: Model.Ref
  readonly afterCompaction: boolean
}
type WiredItem =
  | PartItem
  | {
      readonly kind: "reasoning"
      readonly wire: string
      readonly messageID: SessionMessage.ID
      readonly index: number
      readonly label: string
      readonly text: string
      readonly chars: number
      readonly est: number
      readonly meta?: string
      readonly ref: ItemRef
    }
  | {
      readonly kind: "media"
      readonly wire: string
      readonly role: RawRole
      readonly count: number
      readonly pdfs: number
      readonly label: string
      readonly meta?: string
      readonly est: number
      readonly ref?: ItemRef
      readonly skipRaw?: boolean
    }
type EpochItem =
  | { readonly kind: "user_boundary" }
  | {
      readonly kind: "stat"
      readonly execPure?: number
      readonly execMixed?: number
      readonly skillLoaded?: number
      readonly cmUpdate?: number
      readonly mcpUpdate?: number
    }
  | StepEvent
  | WiredItem

interface ProjectedEpoch {
  readonly sessionID: SessionSchema.ID
  readonly throughSeq: number
  readonly compactionCount: number
  readonly compactionSeq: number
  readonly sessionModel: Model.Ref | undefined
  readonly lastModel: Model.Ref | undefined
  readonly measuredPrompt: number
  readonly messageCount: number
  readonly reasoningNativeBytes: number
  readonly media: { readonly count: number; readonly bytes: number; readonly dims: ReadonlyArray<MediaDim> }
  readonly rawValues: Readonly<Record<string, Schema.Json>>
  readonly items: ReadonlyArray<EpochItem>
}
interface MutableBucket {
  est: number
  count: number
  provTok: number
  deltaTok: number
  estOnlyTok: number
  items: BucketItem[]
}

const MAX_EPOCH_CACHE_SESSIONS = 32
const epochCache = new WeakMap<DatabaseService, Map<string, { readonly key: string; readonly epoch: ProjectedEpoch }>>()
const nonNegInt = (v: unknown) => (typeof v === "number" && Number.isFinite(v) ? Math.max(0, Math.round(v)) : 0)
const toModelRef = (v: { readonly id: string; readonly providerID: string; readonly variant?: string }): Model.Ref => ({
  id: Model.ID.make(v.id),
  providerID: Provider.ID.make(v.providerID),
  ...(v.variant ? { variant: Model.VariantID.make(v.variant) } : {}),
})
const dataUriBytes = (uri: string) => {
  const comma = uri.startsWith("data:") ? uri.indexOf(",") : -1
  return comma >= 0 ? Math.round((uri.length - comma - 1) * 0.75) : 0
}
const mediaEstFor = (imgs: number, pdfs: number) =>
  (imgs - pdfs) * SessionCompaction.IMAGE_TOKEN_ESTIMATE + pdfs * SessionCompaction.PDF_TOKEN_ESTIMATE
const formatKB = (b: number) => (b < 1024 ? `${b} B` : `${(b / 1024).toFixed(b >= 10_240 ? 0 : 1)} KB`)
const jsonChars = (v: unknown, depth = 0): number => {
  if (v === null || v === undefined) return 4
  if (typeof v === "string") return v.length + 2
  if (typeof v === "number") return Number.isFinite(v) ? String(v).length : 4
  if (typeof v === "boolean") return v ? 4 : 5
  if (depth >= 12) return 16
  if (Array.isArray(v)) return v.reduce((s, x, i) => s + (i > 0 ? 1 : 0) + jsonChars(x, depth + 1), 2)
  if (typeof v === "object") {
    let sum = 2,
      first = true
    for (const [k, x] of Object.entries(v)) {
      if (x === undefined) continue
      sum += (first ? 0 : 1) + k.length + 3 + jsonChars(x, depth + 1)
      first = false
    }
    return sum
  }
  return 0
}

const loadHeader = Effect.fnUntraced(function* (db: DatabaseService, sessionID: SessionSchema.ID) {
  const h = yield* db
    .select({
      directory: SessionTable.directory,
      workspaceID: SessionTable.workspace_id,
      agent: SessionTable.agent,
      model: SessionTable.model,
      timeCreated: SessionTable.time_created,
      timeUpdated: SessionTable.time_updated,
      ti: SessionTable.tokens_input,
      to: SessionTable.tokens_output,
      tr: SessionTable.tokens_reasoning,
      tcr: SessionTable.tokens_cache_read,
      tcw: SessionTable.tokens_cache_write,
      eventSeq: sql<number | null>`(SELECT seq FROM ${EventSequenceTable} WHERE aggregate_id = ${sessionID})`,
      maxSeq: sql<number | null>`(SELECT max(seq) FROM ${SessionMessageTable} WHERE session_id = ${sessionID})`,
      msgCount: sql<number>`(SELECT count(*) FROM ${SessionMessageTable} WHERE session_id = ${sessionID})`,
      measuredSeq: sql<
        number | null
      >`(SELECT max(seq) FROM ${SessionMessageTable} WHERE session_id = ${sessionID} AND type = 'assistant' AND json_extract(data, '$.tokens.input') IS NOT NULL)`,
      compactSeq: sql<
        number | null
      >`(SELECT max(seq) FROM ${SessionMessageTable} WHERE session_id = ${sessionID} AND type = 'compaction' AND json_extract(data, '$.status') = 'completed')`,
      instThrough: sql<
        number | null
      >`(SELECT through_seq FROM ${InstructionStateTable} WHERE session_id = ${sessionID})`,
      instEpoch: sql<number | null>`(SELECT epoch_start FROM ${InstructionStateTable} WHERE session_id = ${sessionID})`,
      partCount: sql<number>`(SELECT count(*) FROM ${SessionPartTable} WHERE session_id = ${sessionID})`,
      partMaxRowid: sql<number | null>`(SELECT max(rowid) FROM ${SessionPartTable} WHERE session_id = ${sessionID})`,
    })
    .from(SessionTable)
    .where(eq(SessionTable.id, sessionID))
    .get()
    .pipe(Effect.orDie)
  if (!h) return yield* new SessionErrors.NotFoundError({ sessionID })
  const throughSeq = nonNegInt(h.maxSeq)
  const mk = h.model ? `${h.model.providerID}/${h.model.id}/${h.model.variant ?? ""}` : ""
  const cacheKey = [
    h.timeCreated,
    h.timeUpdated,
    h.eventSeq ?? -1,
    h.agent ?? "",
    throughSeq,
    h.msgCount,
    h.measuredSeq ?? -1,
    h.compactSeq ?? -1,
    h.ti,
    h.to,
    h.tr,
    h.tcr,
    h.tcw,
    mk,
    h.instThrough ?? -1,
    h.instEpoch ?? -1,
    h.partCount,
    h.partMaxRowid ?? -1,
  ].join(":")
  return { header: h, throughSeq, cacheKey }
})

const getEpoch = Effect.fnUntraced(function* (db: DatabaseService, sessionID: SessionSchema.ID, paths: GlobalPaths) {
  const { header, throughSeq, cacheKey } = yield* loadHeader(db, sessionID)
  let lru = epochCache.get(db)
  if (!lru) epochCache.set(db, (lru = new Map()))
  const hit = lru.get(sessionID)
  if (hit && hit.key === cacheKey) {
    lru.delete(sessionID)
    lru.set(sessionID, hit)
    return { header, epoch: hit.epoch }
  }
  const epoch = yield* projectEpoch(db, sessionID, throughSeq, header.model, paths)
  if (lru.has(sessionID)) {
    lru.delete(sessionID)
  } else if (lru.size >= MAX_EPOCH_CACHE_SESSIONS) {
    const oldest = lru.keys().next().value
    if (oldest !== undefined) lru.delete(oldest)
  }
  lru.set(sessionID, { key: cacheKey, epoch })
  return { header, epoch }
})

/** Single-pass loader producing one normalized wire-ordered item stream for both `get()` and `raw()`. Zero `blob.data` reads. */
const projectEpoch = Effect.fnUntraced(function* (
  db: DatabaseService,
  sessionID: SessionSchema.ID,
  throughSeq: number,
  rawSessionModel: { readonly id: string; readonly providerID: string; readonly variant?: string } | null,
  paths: GlobalPaths,
): Effect.fn.Return<ProjectedEpoch, SessionErrors.MessageDecodeError> {
  const [compRow, lastRow, instRow] = yield* Effect.all(
    [
      db
        .select({ count: sql<number>`count(*)` })
        .from(SessionMessageTable)
        .where(
          and(
            eq(SessionMessageTable.session_id, sessionID),
            eq(SessionMessageTable.type, "compaction"),
            sql`json_extract(${SessionMessageTable.data}, '$.status') = 'completed'`,
          ),
        )
        .get()
        .pipe(Effect.orDie),
      db
        .select({ model: sql<string | null>`json_extract(${SessionMessageTable.data}, '$.model')` })
        .from(SessionMessageTable)
        .where(and(eq(SessionMessageTable.session_id, sessionID), eq(SessionMessageTable.type, "assistant")))
        .orderBy(desc(SessionMessageTable.seq))
        .limit(1)
        .get()
        .pipe(Effect.orDie),
      db
        .select({ initialValues: InstructionStateTable.initial_values })
        .from(InstructionStateTable)
        .where(eq(InstructionStateTable.session_id, sessionID))
        .get()
        .pipe(Effect.orDie),
    ],
    { concurrency: "unbounded" },
  )

  const sessionModel = rawSessionModel ? toModelRef(rawSessionModel) : undefined
  const targetModel = Option.getOrElse(
    lastRow?.model ? decodeModelRef(lastRow.model) : Option.none(),
    () => sessionModel,
  )

  const [stored, instBlobs] = yield* Effect.all(
    [
      SessionHistory.loadStored(db, sessionID, targetModel ?? "latest"),
      instRow?.initialValues
        ? InstructionState.loadBlobs(db, Object.values(instRow.initialValues), { strict: false })
        : Effect.succeed(new Map()),
    ],
    { concurrency: "unbounded" },
  )

  const rawValues: Record<string, Schema.Json> = {}
  if (instRow?.initialValues) {
    for (const [k, h] of Object.entries(instRow.initialValues)) {
      const v = instBlobs.get(h)
      if (v !== undefined) rawValues[k] = v
    }
  }

  const items: EpochItem[] = []
  const dims: MediaDim[] = []
  const seenHashes = new Set<string>()
  let msgIdx = 0,
    seqId = 0,
    execSeq = 0,
    reasoningNativeBytes = 0,
    mediaCount = 0,
    mediaBytes = 0,
    measuredPrompt = 0,
    afterCompact = false
  let lastModel: Model.Ref | undefined

  const nid = (p: string) => `${p}-${++seqId}`
  const addDim = (meta: SessionBlob.Meta | undefined, hash?: string) => {
    if (!meta || dims.length >= 64 || !meta.width || !meta.height || (hash && seenHashes.has(hash))) return
    if (hash) seenHashes.add(hash)
    dims.push({ width: meta.width, height: meta.height, mime: meta.mime })
  }
  const emit = (p: Omit<PartItem, "kind" | "gid"> & { gid?: string }) =>
    items.push({ kind: "part", gid: p.gid ?? nid("it"), ...p })

  const firstEntry = stored.entries[0]
  const compactionSeq =
    firstEntry?.message.type === "compaction" && firstEntry.message.status === "completed" ? firstEntry.seq : -1

  for (const { message } of stored.entries) {
    switch (message.type) {
      case "agent-switched":
      case "idle":
        break
      case "model-switched":
        if (targetModel && modelSwitched(message, targetModel).length > 0)
          emit({
            wire: `messages[${msgIdx++}]`,
            role: "system",
            cat: "notices",
            label: `Effort: ${message.model.variant ?? "default"}`,
            detail: "effort",
            chars: 0,
            est: 0,
            isModelOutput: false,
            ref: { kind: "message", messageID: message.id },
            skipUsage: true,
          })
        break
      case "location-switched": {
        const text = formatLocationSwitched(message.location.directory)
        emit({
          wire: `messages[${msgIdx++}]`,
          role: "user",
          cat: "notices",
          label: `cwd → ${shortPath(message.location.directory)}`,
          detail: "location switch",
          chars: text.length,
          est: estimateTokens(text.length, 3.8),
          isModelOutput: false,
          ref: { kind: "message", messageID: message.id },
        })
        break
      }
      case "shell": {
        if (message.metadata?.background === true) break
        const text = formatShell(message.command, message.output?.output ?? "")
        items.push({ kind: "user_boundary" })
        emit({
          wire: `messages[${msgIdx++}]`,
          role: "user",
          cat: "shell",
          label: snippet(message.command, 40) || "shell",
          detail: "user shell",
          chars: text.length,
          est: estimateTokens(text.length, 3.1),
          isModelOutput: false,
          ref: { kind: "message", messageID: message.id },
        })
        break
      }
      case "skill":
        if (message.text.length > 0) items.push({ kind: "stat", skillLoaded: 1 })
        emit({
          wire: `messages[${msgIdx++}]`,
          role: "user",
          cat: "skills",
          label: message.name,
          detail: "activated skill",
          chars: message.text.length,
          est: estimateTokens(message.text.length),
          isModelOutput: false,
          ref: { kind: "message", messageID: message.id, name: message.name },
        })
        break
      case "synthetic": {
        const wire = `messages[${msgIdx++}]`,
          spans = classifySynthetic(message, paths)
        spans.forEach((s, i) =>
          emit({
            wire,
            role: "user",
            cat: s.cat,
            label: s.label,
            detail: s.detail,
            meta: s.detail,
            chars: s.chars,
            est: s.est,
            isModelOutput: false,
            ref: { kind: "message", messageID: message.id, ...(spans.length > 1 ? { index: i } : {}) },
          }),
        )
        break
      }
      case "system": {
        const wire = `messages[${msgIdx++}]`,
          spans = routeSystemUpdate(message)
        spans.forEach((s, i) => {
          if (s.cat === "cm_catalog") items.push({ kind: "stat", cmUpdate: 1 })
          if (s.cat === "mcp") items.push({ kind: "stat", mcpUpdate: 1 })
          emit({
            wire,
            role: "system",
            cat: s.cat,
            label: s.label,
            detail: s.source || "system update",
            ...(s.source ? { meta: s.source } : {}),
            chars: s.chars,
            est: s.est,
            isModelOutput: false,
            ref: {
              kind: "message",
              messageID: message.id,
              ...(s.source ? { source: s.source } : {}),
              ...(spans.length > 1 ? { index: i } : {}),
            },
          })
        })
        break
      }
      case "user": {
        const rawFiles = message.files ?? []
        const fileIndices = new Map<object, number>(rawFiles.map((f, i) => [f, i]))
        const files = dedupeUserFiles(rawFiles, (f) => ("uri" in f ? f.uri : f.data)).filter(
          (f) => isTextAttachmentMime(f.mime) || imageMimes.has(f.mime) || f.mime === "application/pdf",
        )
        const skills = (message.skills ?? [])
          .map((skill, origIndex) => ({ skill, origIndex }))
          .filter((entry) => entry.skill.text !== undefined)
        if (!skills.length && !message.text && !files.length) break
        const wire = `messages[${msgIdx++}]`
        items.push({ kind: "user_boundary" })
        for (const { skill: sk, origIndex } of skills) {
          if (sk.text!.length > 0) items.push({ kind: "stat", skillLoaded: 1 })
          emit({
            wire,
            role: "user",
            cat: "skills",
            label: sk.name,
            detail: "inline skill",
            meta: "inline skill",
            chars: sk.text!.length,
            est: estimateTokens(sk.text!.length),
            isModelOutput: false,
            ref: { kind: "user_skill", messageID: message.id, index: origIndex, name: sk.name },
          })
        }
        if (message.text)
          emit({
            wire,
            role: "user",
            cat: "chat",
            label: snippet(message.text, 44) || "User message",
            detail: "user",
            chars: message.text.length,
            est: estimateTokens(message.text.length, 3.8),
            isModelOutput: false,
            ref: { kind: "message", messageID: message.id },
          })
        files.forEach((file, i) => {
          const origIndex = fileIndices.get(file) ?? i
          const hash = "uri" in file && isMediaRef(file.uri) ? SessionStored.refHash(file.uri) : undefined
          const blob = hash ? stored.meta.get(hash) : undefined
          const bytes = blob?.bytes ?? ("data" in file ? Math.round(file.data.length * 0.75) : 0)
          const name = file.name ? shortPath(file.name) : file.mime
          const ref: ItemRef = { kind: "message", messageID: message.id, index: origIndex, name }
          if (isTextAttachmentMime(file.mime)) {
            const wrap =
              file.mime === "text/plain"
                ? formatTextAttachment(file, "").length
                : formatDirectoryAttachment(file, "", bytes > 0).length
            const chars = wrap + ("data" in file ? Buffer.from(file.data, "base64").toString("utf8").length : bytes)
            return emit({
              wire,
              role: "user",
              cat: "files",
              label: name,
              detail: `attached ${formatKB(bytes)}`,
              meta: formatKB(bytes),
              chars,
              est: estimateTokens(chars),
              isModelOutput: false,
              ref,
            })
          }
          const loc = attachmentLocation(file)
          if (loc) {
            const len = `Attached file: ${loc}`.length
            emit({
              wire,
              role: "user",
              cat: "files",
              label: shortPath(loc),
              detail: "attachment path",
              meta: "attachment path",
              chars: len,
              est: estimateTokens(len),
              isModelOutput: false,
              ref,
            })
          }
          mediaCount += 1
          mediaBytes += bytes
          addDim(blob, hash)
          const isPdf = file.mime === "application/pdf"
          items.push({
            kind: "media",
            wire,
            role: "user",
            count: 1,
            pdfs: isPdf ? 1 : 0,
            label: file.name ? shortPath(file.name) : "",
            meta: `${file.mime}${bytes ? ` · ${formatKB(bytes)}` : ""}`,
            est: mediaEstFor(1, isPdf ? 1 : 0),
            ref,
          })
        })
        break
      }
      case "compaction": {
        if (message.status !== "completed") break
        afterCompact = true
        const { lists, notes, listed } = compactionLists(message)
        const sumRef: ItemRef = { kind: "compaction_summary", messageID: message.id }
        if (message.native?.messages !== undefined) {
          const win = Option.getOrUndefined(decodeNative(message.native.messages))
          if (win) {
            let chars = 0,
              est = 0
            for (const wm of win)
              for (const pt of wm.content as ReadonlyArray<ContentPart>) {
                est += SessionCompaction.estimatePart(pt)
                if (pt.type === "text" || pt.type === "reasoning" || pt.type === "compaction")
                  chars += (pt.text ?? "").length
              }
            emit({
              wire: `messages[${msgIdx}..${msgIdx + Math.max(0, win.length - 1)}]`,
              role: "assistant",
              cat: "compaction",
              label: `Native checkpoint (${win.length} msgs)`,
              detail: `${win.length} messages`,
              chars,
              est,
              isModelOutput: false,
              ref: { kind: "compaction_native", messageID: message.id },
            })
            msgIdx += win.length
          }
          if (listed) {
            const len = `${notes}\n\n${listed}`.length
            emit({
              wire: `messages[${msgIdx++}]`,
              role: "user",
              cat: "compaction",
              label: "Checkpoint lists",
              detail: "active work",
              chars: len,
              est: estimateTokens(len),
              isModelOutput: false,
              ref: sumRef,
            })
          }
          break
        }
        const wire = `messages[${msgIdx++}]`,
          full = formatCompactionSummary(message, lists, notes, listed),
          keptText = SessionRecentText.kept(message)
        const sumChars = Math.max(message.summary.length, full.length - keptText.length - listed.length)
        emit({
          wire,
          role: "user",
          cat: "compaction",
          label: "Checkpoint summary",
          detail: "summary",
          chars: sumChars,
          est: estimateTokens(sumChars),
          isModelOutput: false,
          ref: sumRef,
        })
        if (stored.kept.length) {
          stored.kept.forEach((km, i) => {
            const text = SessionRecentText.messageToText(km)
            if (!text) return
            const { label, detail } = describeKeptMessage(km, paths)
            emit({
              wire,
              role: "user",
              cat: "compaction",
              label,
              detail,
              meta: detail,
              chars: text.length,
              est: estimateTokens(text.length),
              isModelOutput: false,
              ref: { kind: "compaction_kept", messageID: km.id, index: i },
            })
          })
        } else if (keptText) {
          emit({
            wire,
            role: "user",
            cat: "compaction",
            label: "Kept recent context",
            detail: "<recent-context>",
            chars: keptText.length,
            est: estimateTokens(keptText.length),
            isModelOutput: false,
            ref: { kind: "compaction_recent", messageID: message.id },
          })
        }
        if (listed)
          emit({
            wire,
            role: "user",
            cat: "compaction",
            label: "Checkpoint lists",
            detail: "active work",
            chars: listed.length,
            est: estimateTokens(listed.length),
            isModelOutput: false,
            ref: sumRef,
          })
        break
      }
      case "assistant": {
        const model = toModelRef(message.model)
        const prompt = message.tokens ? nonNegInt(SessionCompaction.promptTokens(message.tokens)) : 0
        if (message.tokens && prompt > 0) {
          lastModel = model
          measuredPrompt = prompt
          items.push({
            kind: "step",
            messageID: message.id,
            prompt,
            input: nonNegInt(message.tokens.input),
            cacheRead: nonNegInt(message.tokens.cache.read),
            cacheWrite: nonNegInt(message.tokens.cache.write),
            output: nonNegInt(message.tokens.output),
            reasoning: nonNegInt(message.tokens.reasoning),
            model,
            afterCompaction: afterCompact,
          })
          afterCompact = false
        }
        const partIndices = new Map<object, number>(message.content.map((p, i) => [p, i]))
        const { items: keptParts, cut } = selectAssistantItems(message)
        const sameModel =
          !targetModel || (message.model.providerID === targetModel.providerID && message.model.id === targetModel.id)
        const aSlot: WiredItem[] = [],
          tSlots: WiredItem[][] = []

        keptParts.forEach((part, idx) => {
          const origIndex = partIndices.get(part) ?? idx
          if (part.type === "text") {
            if (cut ? !part.text.trim() : !part.text) return
            aSlot.push({
              kind: "part",
              gid: nid("txt"),
              wire: "",
              role: "assistant",
              cat: "chat",
              label: snippet(part.text, 44) || "Assistant reply",
              detail: "reply",
              chars: part.text.length,
              est: estimateTokens(part.text.length, 3.8),
              isModelOutput: true,
              ref: { kind: "assistant_text", messageID: message.id, index: origIndex },
            })
            return
          }
          if (part.type === "reasoning") {
            if (
              cut &&
              !keptParts.slice(idx + 1).some((a) => a.type === "tool" || (a.type === "text" && a.text.trim() !== ""))
            )
              return
            const hasNative = sameModel && part.native !== undefined && Object.keys(part.native).length > 0
            if (!part.text && !hasNative) return
            if (hasNative) reasoningNativeBytes += jsonChars(part.native)
            aSlot.push({
              kind: "reasoning",
              wire: "",
              messageID: message.id,
              index: origIndex,
              label: part.text.trim() ? cleanReasoningLabel(part.text) : "Encrypted thinking",
              text: part.text,
              chars: part.text.length,
              est: estimateTokens(part.text.length, 3.8),
              ...(hasNative ? { meta: "native" } : {}),
              ref: { kind: "reasoning", messageID: message.id, index: origIndex },
            })
            return
          }
          const cls = classifyToolCall(part, () => ++execSeq)
          if (cls.execKind === "pure") items.push({ kind: "stat", execPure: 1 })
          if (cls.execKind === "mixed") items.push({ kind: "stat", execMixed: 1 })
          const gid = nid("tl"),
            ref: ItemRef = { kind: "tool", messageID: message.id, partID: part.id, toolName: part.name }
          const inChars =
            part.name.length +
            (typeof part.state.input === "string" ? part.state.input.length : jsonChars(part.state.input))
          aSlot.push({
            kind: "part",
            gid,
            wire: "",
            role: "assistant",
            cat: cls.cat,
            label: cls.label,
            detail: cls.detail,
            meta: `${part.name} call`,
            chars: inChars,
            est: estimateTokens(inChars, 3.1),
            isModelOutput: true,
            isCm: cls.isCm,
            detailFixed: cls.detailFixed,
            ref,
          })
          if (part.state.status !== "completed" && part.state.status !== "error") return

          const content = part.state.status === "completed" ? part.state.content : (part.state.content ?? [])
          let outChars = part.state.status === "error" ? jsonChars(part.state.error) : 0,
            imgs = 0,
            pdfs = 0,
            imgLabel = "",
            hasText = false
          for (const c of content) {
            if (c.type === "text") {
              outChars += c.text.length
              if (c.text.length > 0) hasText = true
              continue
            }
            const hash = isMediaRef(c.uri) ? SessionStored.refHash(c.uri) : undefined
            const blob = hash ? stored.meta.get(hash) : undefined
            if (SessionCompaction.estimateMedia(c.mime) > 0) {
              imgs += 1
              if (c.mime === "application/pdf") pdfs += 1
              if (!imgLabel && c.name) imgLabel = shortPath(c.name)
              mediaCount += 1
              mediaBytes += blob?.bytes ?? dataUriBytes(c.uri)
              addDim(blob, hash)
            }
          }
          if (cls.loadedSkill && hasText) items.push({ kind: "stat", skillLoaded: 1 })
          const outEst = estimateTokens(outChars, 3.1),
            mEst = mediaEstFor(imgs, pdfs)
          const resItem: PartItem = {
            kind: "part",
            gid,
            wire: "",
            role: part.executed ? "assistant" : "tool",
            cat: cls.cat,
            label: cls.label,
            detail: cls.detail,
            meta: imgs ? `${part.name} · ${imgs} media` : `${part.name} result`,
            chars: outChars,
            est: outEst,
            rawTokens: outEst + mEst,
            isModelOutput: false,
            isCm: cls.isCm,
            detailFixed: cls.detailFixed,
            ref,
            skipUsage: outChars <= 0,
            skipRaw: part.executed === true && outChars <= 0 && mEst <= 0,
          }
          const mItem: WiredItem | undefined = imgs
            ? {
                kind: "media",
                wire: "",
                role: "tool",
                count: imgs,
                pdfs,
                label: imgLabel || cls.label,
                est: mEst,
                ref,
                skipRaw: true,
              }
            : undefined
          if (part.executed === true) {
            aSlot.push(resItem)
            if (mItem) aSlot.push(mItem)
          } else {
            tSlots.push(mItem ? [resItem, mItem] : [resItem])
          }
        })
        if (aSlot.length) {
          const w = `messages[${msgIdx++}]`
          for (const it of aSlot) items.push({ ...it, wire: w })
        }
        for (const group of tSlots) {
          const w = `messages[${msgIdx++}]`
          for (const it of group) items.push({ ...it, wire: w })
        }
        break
      }
    }
  }

  return {
    sessionID,
    throughSeq,
    compactionCount: nonNegInt(compRow?.count),
    compactionSeq,
    sessionModel,
    lastModel,
    measuredPrompt,
    messageCount: msgIdx,
    reasoningNativeBytes,
    media: { count: mediaCount, bytes: mediaBytes, dims },
    rawValues,
    items,
  }
})

function distribute(weights: ReadonlyArray<number>, total: number): number[] {
  if (!weights.length || total <= 0) return weights.map(() => 0)
  const sum = weights.reduce((a, w) => a + Math.max(1, w), 0)
  let used = 0
  const alloc = weights.map((w) => {
    const share = Math.floor((Math.max(1, w) / sum) * total)
    used += share
    return share
  })
  for (let i = 0; i < alloc.length && used < total; i++, used++) alloc[i]! += 1
  return alloc
}

const addTokens = (b: MutableBucket, tok: number, src: Measurement) => {
  if (tok <= 0) return
  b.est += tok
  if (src === "provider") b.provTok += tok
  else if (src === "delta") b.deltaTok += tok
  else b.estOnlyTok += tok
}

const scaleItem = (it: BucketItem, f: number): BucketItem => ({
  ...it,
  tokens: Math.round(it.tokens * f),
  ...(it.inTok === undefined ? {} : { inTok: Math.round(it.inTok * f) }),
  ...(it.outTok === undefined ? {} : { outTok: Math.round(it.outTok * f) }),
})

function subtractBucket(b: MutableBucket, amount: number, order: "newest" | "oldest"): number {
  const drop = Math.min(b.est, Math.max(0, Math.round(amount)))
  if (drop <= 0) return 0
  const ratio = (b.est - drop) / b.est
  b.est -= drop
  b.provTok = Math.round(b.provTok * ratio)
  b.deltaTok = Math.round(b.deltaTok * ratio)
  b.estOnlyTok = Math.max(0, b.est - b.provTok - b.deltaTok)
  if (b.est <= 0) {
    b.items = []
    b.count = 0
    return drop
  }
  let rem = Math.max(drop, b.items.reduce((s, it) => s + it.tokens, 0) - b.est)
  let start = 0,
    end = b.items.length
  while (rem > 0 && start < end) {
    const idx = order === "newest" ? end - 1 : start
    const cur = b.items[idx]!
    if (cur.tokens <= rem) {
      rem -= cur.tokens
      b.count = Math.max(0, b.count - 1)
      if (order === "newest") end -= 1
      else start += 1
    } else {
      const nextTokens = cur.tokens - rem
      const itemRatio = cur.tokens > 0 ? nextTokens / cur.tokens : 0
      let nextIn = cur.inTok === undefined ? undefined : Math.round(cur.inTok * itemRatio)
      let nextOut = cur.outTok === undefined ? undefined : Math.round(cur.outTok * itemRatio)
      if (nextIn !== undefined && nextOut !== undefined && nextIn + nextOut !== nextTokens) {
        if (nextOut >= nextIn) nextOut = Math.max(0, nextTokens - nextIn)
        else nextIn = Math.max(0, nextTokens - nextOut)
      } else if (nextIn !== undefined && nextOut === undefined) {
        nextIn = nextTokens
      } else if (nextOut !== undefined && nextIn === undefined) {
        nextOut = nextTokens
      }
      b.items[idx] = {
        ...cur,
        tokens: nextTokens,
        ...(nextIn === undefined ? {} : { inTok: nextIn }),
        ...(nextOut === undefined ? {} : { outTok: nextOut }),
      }
      rem = 0
    }
  }
  if (start > 0 || end < b.items.length) b.items = b.items.slice(start, end)
  return drop
}

function seedBaseline(buckets: Record<BucketID, MutableBucket>, prompt: DetailedPrompt) {
  let skillIndexCount = 0,
    seq = 0
  const fill = (
    b: MutableBucket,
    total: number,
    rows: ReadonlyArray<{ id: string; label: string; detail: string; weight: number; ref: ItemRef }>,
  ) => {
    const alloc = distribute(
      rows.map((r) => r.weight),
      total,
    )
    addTokens(b, total, "estimated")
    b.count += rows.length
    rows.forEach((r, i) => {
      const tok = alloc[i] ?? 0
      if (tok > 0) b.items.push({ id: r.id, label: r.label, detail: r.detail, tokens: tok, ref: r.ref })
    })
  }
  for (const s of prompt.system) {
    if (s.tokens <= 0) continue
    const raw = prompt.rawValues[s.source],
      b = buckets[s.category]
    if (s.source === "core/codemode" && raw !== undefined) {
      const cm = Option.getOrUndefined(decodeCM(raw))
      if (cm?.namespaces.length) {
        fill(
          b,
          s.tokens,
          cm.namespaces.map((ns, i) => ({
            id: `cmcat-${i}-${ns.name}`,
            label: ns.name,
            detail: `${ns.entries.length}/${ns.tools.length} shown`,
            weight: CodeModeCatalog.namespaceLine(ns).length + ns.entries.reduce((a, e) => a + e.line.length + 1, 0),
            ref: { kind: "instruction_codemode", source: s.source, name: ns.name },
          })),
        )
        continue
      }
    }
    if (s.source === "core/mcp-guidance" && raw !== undefined) {
      const sv = Option.getOrUndefined(decodeMcp(raw))
      if (sv?.length) {
        fill(
          b,
          s.tokens,
          sv.map((x, i) => ({
            id: `mcp-${i}-${x.server}`,
            label: x.server || "mcp server",
            detail: "server instructions",
            weight: McpInstructions.entries([x]).join("\n").length,
            ref: { kind: "instruction_mcp", source: s.source, index: i, name: x.server || "mcp server" },
          })),
        )
        continue
      }
    }
    if (s.source === "core/skill-guidance" && raw !== undefined) {
      const sk = Option.getOrUndefined(decodeSkill(raw))
      if (sk?.length) {
        skillIndexCount = sk.length
        fill(
          b,
          s.tokens,
          sk.map((x, i) => ({
            id: `skidx-${i}-${x.id || x.name}`,
            label: x.id || x.name || "skill",
            detail: "index desc",
            weight: SkillInstructions.entries([x]).join("\n").length,
            ref: { kind: "instruction_skill", source: s.source, index: i, name: x.id || x.name || "skill" },
          })),
        )
        continue
      }
    }
    if (s.source === "core/reference-guidance" && raw !== undefined) {
      const rf = Option.getOrUndefined(decodeRef(raw))
      if (rf?.length) {
        fill(
          b,
          s.tokens,
          rf.map((x, i) => ({
            id: `ref-${i}-${x.name}`,
            label: x.name || "reference",
            detail: "project reference",
            weight: ReferenceInstructions.entries([x]).join("\n").length,
            ref: { kind: "instruction_reference", source: s.source, index: i, name: x.name || "reference" },
          })),
        )
        continue
      }
    }
    addTokens(b, s.tokens, "estimated")
    b.count += 1
    b.items.push({
      id: `sys-${++seq}-${s.source}`,
      label: s.label,
      ...(s.meta ? { detail: s.meta } : {}),
      tokens: s.tokens,
      ref: s.ref,
    })
  }
  if (prompt.toolTokens > 0) {
    addTokens(buckets.cm_catalog, prompt.toolTokens, "estimated")
    buckets.cm_catalog.count += prompt.toolCount
    buckets.cm_catalog.items.push({
      id: `tools-schemas-${prompt.toolCount}`,
      label: `Native tool schemas (${prompt.toolCount})`,
      detail: "tool definitions",
      tokens: prompt.toolTokens,
      ref: { kind: "tools" },
    })
  }
  if (prompt.extraMessageTokens && prompt.extraMessageTokens > 0) {
    addTokens(buckets.notices, prompt.extraMessageTokens, "estimated")
    buckets.notices.count += Math.max(1, prompt.extraMessageCount ?? 1)
    buckets.notices.items.push({
      id: "plugin-extra-msgs",
      label: `Plugin-injected messages (${prompt.extraMessageCount ?? 1})`,
      detail: "session.context hook",
      tokens: prompt.extraMessageTokens,
    })
  }
  return { skillIndexCount, rendered: prompt.available && prompt.system.length > 0 }
}

function attributeEpoch(epoch: ProjectedEpoch, prompt: DetailedPrompt, topItems: number) {
  const empty = (): MutableBucket => ({ est: 0, count: 0, provTok: 0, deltaTok: 0, estOnlyTok: 0, items: [] })
  const buckets: Record<BucketID, MutableBucket> = {
    codemode: empty(),
    files: empty(),
    shell: empty(),
    agents: empty(),
    media: empty(),
    compaction: empty(),
    notices: empty(),
    skills: empty(),
    agents_global: empty(),
    agents_local: empty(),
    mcp: empty(),
    cm_catalog: empty(),
    baseline: empty(),
    reasoning: empty(),
    chat: empty(),
  }
  const base = seedBaseline(buckets, prompt)
  let codeInTok = 0,
    codeOutTok = 0,
    execPure = 0,
    execMixed = 0,
    skillLoaded = 0,
    cmUpdates = 0,
    mcpUpdates = 0
  let mediaMeasTok = 0,
    mediaMeasCnt = 0,
    turnRsnLive = 0,
    calChars = 0,
    calToks = 0,
    rsnSeq = 0
  let prevOut = 0,
    prevRsn = 0,
    totIn = 0,
    totCr = 0,
    totCw = 0,
    misses = 0
  let prevPrompt: number | undefined,
    lastStep: StepEvent | undefined,
    prevModel = "",
    prevWasUser = false,
    rsnDropped = false
  let pendOut: PartItem[] = [],
    pendIn: PartItem[] = [],
    pendRsn: Array<Extract<EpochItem, { kind: "reasoning" }>> = []
  let pendImgs = 0,
    pendPdfs = 0,
    pendImgLabel = "",
    pendImgRef: ItemRef | undefined
  const steps: Step[] = []

  for (const ev of epoch.items) {
    if (ev.kind === "user_boundary") {
      prevWasUser = true
      continue
    }
    if (ev.kind === "stat") {
      execPure += ev.execPure ?? 0
      execMixed += ev.execMixed ?? 0
      skillLoaded += ev.skillLoaded ?? 0
      cmUpdates += ev.cmUpdate ?? 0
      mcpUpdates += ev.mcpUpdate ?? 0
      continue
    }
    if (ev.kind === "part") {
      if (!ev.skipUsage) (ev.isModelOutput ? pendOut : pendIn).push(ev)
      continue
    }
    if (ev.kind === "reasoning") {
      pendRsn.push(ev)
      continue
    }
    if (ev.kind === "media") {
      pendImgs += ev.count
      pendPdfs += ev.pdfs
      if (!pendImgLabel && ev.label) pendImgLabel = ev.label
      if (!pendImgRef && ev.ref) pendImgRef = ev.ref
      continue
    }

    const isFirst = prevPrompt === undefined,
      delta = isFirst ? ev.prompt : ev.prompt - prevPrompt!
    const mk = `${ev.model.providerID}/${ev.model.id}`,
      switched = prevModel !== "" && mk !== prevModel,
      stepIdx = steps.length + 1
    const outEst = pendOut.reduce((s, e) => s + e.est, 0),
      inEst = pendIn.reduce((s, e) => s + e.est, 0),
      inChars = pendIn.reduce((s, e) => s + e.chars, 0)
    let outAlloc = pendOut.map((e) => e.est),
      inAlloc = pendIn.map((e) => e.est)
    let outSrc: Measurement = "estimated",
      inSrc: Measurement = "estimated",
      imgSrc: Measurement = "estimated",
      rsnAdd = 0,
      imgAdd = 0

    if (isFirst) {
      rsnAdd = pendRsn.reduce((s, e) => s + e.est, 0)
      if (pendImgs > 0) imgAdd = mediaEstFor(pendImgs, pendPdfs)
    } else if (switched) {
      if (delta < 0 && buckets.reasoning.est > 0) subtractBucket(buckets.reasoning, -delta + prevOut + inEst, "newest")
      const pendMediaEst = pendImgs > 0 ? mediaEstFor(pendImgs, pendPdfs) : 0
      const curSum = BUCKET_ORDER.reduce((s, id) => s + buckets[id].est, 0)
      const target = Math.max(0, ev.prompt - outEst - inEst - pendMediaEst)
      const ratio = curSum > 0 && target > 0 ? Math.max(0.45, Math.min(2.2, target / curSum)) : 1
      if (Math.abs(ratio - 1) > 0.02) {
        for (const id of BUCKET_ORDER) {
          const b = buckets[id]
          if (b.est <= 0) continue
          b.est = Math.round(b.est * ratio)
          b.provTok = Math.min(b.est, Math.round(b.provTok * ratio))
          b.deltaTok = Math.min(Math.max(0, b.est - b.provTok), Math.round(b.deltaTok * ratio))
          b.estOnlyTok = Math.max(0, b.est - b.provTok - b.deltaTok)
          b.items = b.items.map((it) => scaleItem(it, ratio)).filter((it) => it.tokens > 0)
          if (b.est === 0) b.count = 0
        }
        codeInTok = Math.round(codeInTok * ratio)
        codeOutTok = Math.round(codeOutTok * ratio)
        mediaMeasTok = Math.round(mediaMeasTok * ratio)
      }
      if (pendImgs > 0) imgAdd = pendMediaEst
      turnRsnLive = 0
      calChars = 0
      calToks = 0
    } else if (delta < 0) {
      const drop = -delta
      if (prevWasUser && turnRsnLive > 0) {
        rsnDropped = true
        subtractBucket(buckets.reasoning, Math.min(turnRsnLive, drop + prevOut + inEst), "newest")
        turnRsnLive = 0
      } else if (!prevWasUser && drop >= 800 && buckets.media.est > 0)
        mediaMeasTok = Math.max(0, mediaMeasTok - subtractBucket(buckets.media, drop + prevOut + inEst, "oldest"))
      if (prevOut > 0 && pendOut.length) {
        outAlloc = distribute(
          pendOut.map((e) => e.chars),
          prevOut,
        )
        outSrc = "provider"
      }
    } else {
      const usedOut = Math.min(prevOut > 0 && pendOut.length ? prevOut : outEst, delta)
      if (pendOut.length) {
        outAlloc = distribute(
          pendOut.map((e) => e.chars),
          usedOut,
        )
        if (prevOut > 0) outSrc = "provider"
      }
      const remOut = Math.max(0, delta - usedOut),
        rsnTarget = prevRsn > 0 ? prevRsn : pendRsn.reduce((s, e) => s + e.est, 0)
      const inEstCal =
        inChars > 0
          ? Math.round(inChars / (calToks >= 2000 ? Math.max(1.8, Math.min(4.5, calChars / calToks)) : 3.1))
          : 0
      if (pendImgs === 0) {
        if (rsnTarget > 0) {
          const gap = remOut - inEstCal
          if (prevWasUser && gap < rsnTarget * 0.35) {
            rsnDropped = true
            if (gap < -200 && turnRsnLive > 0) subtractBucket(buckets.reasoning, Math.min(turnRsnLive, -gap), "newest")
            turnRsnLive = 0
          } else rsnAdd = Math.min(rsnTarget, Math.max(0, remOut - Math.round(inChars / 6.5)))
        }
        if (prevWasUser && turnRsnLive > 0 && remOut < inEstCal - 200) {
          subtractBucket(buckets.reasoning, Math.min(turnRsnLive, inEstCal - remOut), "newest")
          rsnDropped = true
          turnRsnLive = 0
        }
        if (prevWasUser) turnRsnLive = 0
        const budget = Math.max(0, remOut - rsnAdd)
        if (pendIn.length && inChars > 0 && budget > 0) {
          const cpt = inChars / budget
          if (cpt >= 0.9 && cpt <= 7.5) {
            inAlloc = distribute(
              pendIn.map((e) => e.chars),
              budget,
            )
            inSrc = "delta"
            if (inChars >= 400 && cpt >= 1.5 && cpt <= 5.0) {
              calChars += inChars
              calToks += budget
            }
          }
        } else if (!pendIn.length && rsnTarget > 0 && remOut > rsnAdd && remOut <= rsnTarget * 1.15) rsnAdd = remOut
      } else {
        if (rsnTarget > 0 && (!prevWasUser || remOut > rsnTarget + inEstCal + pendImgs * 180))
          rsnAdd = Math.min(rsnTarget, Math.max(0, remOut - inEstCal))
        const rem = Math.max(0, remOut - rsnAdd),
          textUse = Math.min(rem, inEstCal),
          cand = rem - textUse
        if (pendIn.length)
          inAlloc = distribute(
            pendIn.map((e) => e.chars),
            textUse,
          )
        if (
          cand / pendImgs >= 120 &&
          cand <= (pendImgs - pendPdfs) * 6_000 + pendPdfs * 60_000 &&
          textUse <= Math.max(4200, cand * 3.5)
        ) {
          imgAdd = cand
          imgSrc = "delta"
          mediaMeasTok += cand
          mediaMeasCnt += pendImgs
        } else imgAdd = mediaEstFor(pendImgs, pendPdfs)
      }
    }

    const merged = new Map<
      string,
      {
        id: string
        cat: BucketID
        label: string
        detail: string
        fixed: boolean
        tokens: number
        inTok: number
        outTok: number
        ref?: ItemRef
      }
    >()
    const record = (e: PartItem, tok: number, isModelOutput: boolean, src: Measurement) => {
      if (tok <= 0) return
      addTokens(buckets[e.cat], tok, src)
      if (e.isCm) {
        if (isModelOutput) codeInTok += tok
        else codeOutTok += tok
      }
      const cur = merged.get(e.gid)
      if (cur) {
        cur.tokens += tok
        if (isModelOutput) cur.inTok += tok
        else cur.outTok += tok
        return
      }
      merged.set(e.gid, {
        id: e.gid,
        cat: e.cat,
        label: e.label,
        detail: e.detail,
        fixed: e.detailFixed ?? true,
        tokens: tok,
        inTok: isModelOutput ? tok : 0,
        outTok: isModelOutput ? 0 : tok,
        ...(e.ref ? { ref: e.ref } : {}),
      })
    }
    pendOut.forEach((e, i) => record(e, outAlloc[i] ?? 0, true, outSrc))
    pendIn.forEach((e, i) => record(e, inAlloc[i] ?? 0, false, inSrc))

    const catSum = new Map<BucketID, number>()
    let topLabel = "",
      topTok = -1
    const track = (cat: BucketID, label: string, tok: number) => {
      catSum.set(cat, (catSum.get(cat) ?? 0) + tok)
      if (tok > topTok) {
        topTok = tok
        topLabel = label
      }
    }
    for (const m of merged.values()) {
      buckets[m.cat].count += 1
      const detail =
        m.cat === "codemode" && m.inTok + m.outTok > 0 && !m.fixed
          ? `${m.detail ? `${m.detail} · ` : ""}${Math.round((m.outTok / (m.inTok + m.outTok)) * 100)}% out`
          : m.detail
      buckets[m.cat].items.push({
        id: m.id,
        label: m.label,
        ...(detail ? { detail } : {}),
        tokens: m.tokens,
        ...(m.inTok ? { inTok: m.inTok } : {}),
        ...(m.outTok ? { outTok: m.outTok } : {}),
        step: stepIdx,
        ...(m.ref ? { ref: m.ref } : {}),
      })
      track(m.cat, m.label, m.tokens)
    }
    if (rsnAdd > 0) {
      addTokens(buckets.reasoning, rsnAdd, prevRsn > 0 ? "provider" : "estimated")
      buckets.reasoning.count += Math.max(1, pendRsn.length)
      turnRsnLive += rsnAdd
      const vis = pendRsn.find((r) => r.text.trim()),
        first = vis ?? pendRsn[0]
      const label = vis ? cleanReasoningLabel(vis.text) : "Encrypted thinking"
      buckets.reasoning.items.push({
        id: `rsn-${++rsnSeq}`,
        label,
        detail: prevRsn > 0 ? "provider measured" : "visible text",
        tokens: rsnAdd,
        outTok: rsnAdd,
        step: stepIdx,
        ...(first ? { ref: first.ref } : {}),
      })
      track("reasoning", label, rsnAdd)
    }
    if (imgAdd > 0) {
      addTokens(buckets.media, imgAdd, imgSrc)
      buckets.media.count += pendImgs
      const allPdf = pendPdfs > 0 && pendPdfs === pendImgs,
        per = Math.round(imgAdd / pendImgs)
      const label =
        pendImgLabel ||
        (allPdf
          ? `${pendPdfs} ${pendPdfs === 1 ? "PDF" : "PDFs"}`
          : `${pendImgs} ${pendImgs === 1 ? "image" : "images"}`)
      buckets.media.items.push({
        id: `img-s-${stepIdx}`,
        label,
        detail: allPdf ? `~${per} tok/pdf` : `~${per} tok/img`,
        tokens: imgAdd,
        outTok: imgAdd,
        step: stepIdx,
        ...(pendImgRef ? { ref: pendImgRef } : {}),
      })
      track("media", label, imgAdd)
    }

    let primaryCat: BucketID = isFirst ? "baseline" : "codemode",
      bestCat = -1
    for (const [c, t] of catSum)
      if (t > bestCat) {
        bestCat = t
        primaryCat = c
      }
    steps.push({
      index: stepIdx,
      messageID: ev.messageID,
      prompt: ev.prompt,
      delta,
      cacheRead: ev.cacheRead,
      cachePct: Math.round((ev.cacheRead / ev.prompt) * 100),
      modelSwitched: switched,
      afterCompaction: ev.afterCompaction && isFirst,
      primaryCat,
      label: (isFirst ? "initial request" : topLabel || (prevWasUser ? "user turn" : "continuation")).slice(0, 36),
    })

    prevPrompt = ev.prompt
    prevOut = ev.output
    prevRsn = ev.reasoning
    prevModel = mk
    prevWasUser = false
    lastStep = ev
    totIn += ev.input
    totCr += ev.cacheRead
    totCw += ev.cacheWrite
    if (steps.length > 1 && ev.cacheRead / ev.prompt < 0.5) misses += 1
    pendOut = []
    pendIn = []
    pendRsn = []
    pendImgs = 0
    pendPdfs = 0
    pendImgLabel = ""
    pendImgRef = undefined
  }

  const measured = lastStep?.prompt ?? 0,
    estTotal = BUCKET_ORDER.reduce((s, id) => s + buckets[id].est, 0)
  const over = measured > 0 && estTotal > measured ? (estTotal - measured) / measured : 0
  const overPct = over > 0 ? Math.max(1, Math.round(over * 100)) : 0
  const scale = over > 0 && over <= 0.15 ? measured / estTotal : 1
  const reconcile: Reconcile =
    measured <= 0
      ? { kind: "no_request" }
      : estTotal <= measured
        ? { kind: "under", unattributed: measured - estTotal }
        : over <= 0.05
          ? { kind: "tolerance", overPct, scale }
          : over <= 0.15
            ? { kind: "drift", overPct, scale }
            : { kind: "mismatch", overPct }
  const scaled = reconcile.kind === "tolerance" || reconcile.kind === "drift"
  const denom = measured > 0 && reconcile.kind !== "mismatch" ? measured : Math.max(1, estTotal)

  const builtBuckets: Bucket[] = BUCKET_ORDER.flatMap((id): Bucket[] => {
    const b = buckets[id]
    if (b.est <= 0) return []
    const tokens = scaled ? Math.round(b.est * scale) : b.est
    const mKind: Measurement =
      b.provTok > 0 && !b.deltaTok && !b.estOnlyTok
        ? "provider"
        : b.provTok + b.deltaTok > b.estOnlyTok
          ? "delta"
          : "estimated"
    const meta: BucketMeta | undefined =
      id === "codemode"
        ? {
            inTok: scaled ? Math.round(codeInTok * scale) : codeInTok,
            outTok: scaled ? Math.round(codeOutTok * scale) : codeOutTok,
            pureCount: execPure,
            mixedCount: execMixed,
          }
        : id === "skills"
          ? { indexCount: base.skillIndexCount, loadedCount: skillLoaded }
          : id === "cm_catalog" && cmUpdates > 0
            ? { updateCount: cmUpdates }
            : id === "mcp" && mcpUpdates > 0
              ? { updateCount: mcpUpdates }
              : id === "baseline"
                ? { rendered: base.rendered }
                : undefined
    const items = (scaled ? b.items.map((it) => scaleItem(it, scale)) : b.items)
      .toSorted((a, c) => c.tokens - a.tokens)
      .slice(0, topItems)
    return [
      {
        id,
        group: SETUP_BUCKETS.has(id) ? "setup" : "session",
        tokens,
        shareUsed: tokens / denom,
        count: nonNegInt(b.count),
        measured: mKind,
        ...(meta ? { meta } : {}),
        items,
      },
    ]
  }).toSorted((a, b) => b.tokens - a.tokens || buckets[b.id].est - buckets[a.id].est)

  const lastPct = measured > 0 ? Math.round(((lastStep?.cacheRead ?? 0) / measured) * 100) : 0
  const sessSum = totIn + totCr + totCw
  return {
    lastStep,
    reconcile,
    reasoningDroppedOnTurn: rsnDropped,
    buckets: builtBuckets,
    steps: steps.slice(-200),
    mediaMeasuredTok: scaled ? Math.round(mediaMeasTok * scale) : mediaMeasTok,
    mediaMeasuredCount: mediaMeasCnt,
    cache: {
      lastPct,
      sessionPct: sessSum > 0 ? Math.round((totCr / sessSum) * 10_000) / 100 : lastPct,
      last: { input: lastStep?.input ?? 0, read: lastStep?.cacheRead ?? 0, write: lastStep?.cacheWrite ?? 0 },
      session: { input: totIn, read: totCr, write: totCw },
      misses,
      steps: steps.length,
    },
  }
}

const resolveWindowLimits = Effect.fnUntraced(function* (modelRef: Model.Ref | undefined) {
  const models = modelRef ? Option.getOrUndefined(yield* Effect.serviceOption(Model.Service)) : undefined
  const info = modelRef && models ? yield* models.get(modelRef.providerID, modelRef.id) : undefined
  const limit = info ? nonNegInt(SessionCompaction.inputWindow(info.limit)) : 0
  if (!info || limit <= 0) return {}
  const cfg = Option.getOrUndefined(yield* Effect.serviceOption(Config.Service))
  let buffer: SessionCompaction.Settings["buffer"]
  if (cfg)
    for (const e of (yield* cfg.entries()) as readonly Entry[])
      if (e.type === "document" && e.info.compaction?.buffer !== undefined) buffer = e.info.compaction.buffer
  const ceiling = SessionCompaction.calculateCeiling(info.limit, buffer)
  if (!Number.isFinite(ceiling)) return { limit }
  const compactionTrigger = Math.max(0, Math.min(limit, Math.round(ceiling)))
  return { limit, compactionTrigger, reserve: Math.max(0, limit - compactionTrigger) }
})

const globalPaths = Effect.fnUntraced(function* (): Effect.fn.Return<GlobalPaths> {
  const g = Option.getOrUndefined(yield* Effect.serviceOption(Global.Service))
  return { home: g?.home ?? "", config: g?.config ?? "" }
})

export const get = Effect.fn("SessionContextUsage.get")(function* (
  input: Input,
): Effect.fn.Return<Info, SessionErrors.NotFoundError | SessionErrors.MessageDecodeError, Database.Service> {
  const { db } = yield* Database.Service
  const paths = yield* globalPaths()
  const { header, epoch } = yield* getEpoch(db, input.sessionID, paths)
  const model = epoch.lastModel ?? epoch.sessionModel
  const [limits, detailed] = yield* Effect.all(
    [
      resolveWindowLimits(model),
      resolvePrompt({
        db,
        sessionID: input.sessionID,
        sessionCreatedAt: header.timeCreated,
        agentID: header.agent ?? undefined,
        model,
        sessionModel: epoch.sessionModel,
        compactionSeq: epoch.compactionSeq,
        instEpochStart: header.instEpoch,
        instThroughSeq: header.instThrough,
        targetLocation: { directory: header.directory, workspaceID: header.workspaceID ?? undefined },
        rawValues: epoch.rawValues,
        includeText: input.includeText === true,
        paths,
      }),
    ],
    { concurrency: "unbounded" },
  )
  const attr = attributeEpoch(epoch, detailed, input.topItems ?? 12)
  return {
    sessionID: epoch.sessionID,
    throughSeq: epoch.throughSeq,
    compacted: epoch.compactionCount > 0,
    compactionCount: epoch.compactionCount,
    window: {
      measured: attr.lastStep?.prompt ?? 0,
      ...limits,
      lastOutput: attr.lastStep?.output ?? 0,
      lastReasoning: attr.lastStep?.reasoning ?? 0,
      ...(model ? { model } : {}),
    },
    cache: attr.cache,
    reconcile: attr.reconcile,
    reasoningNativeBytes: epoch.reasoningNativeBytes,
    reasoningDroppedOnTurn: attr.reasoningDroppedOnTurn,
    media: { ...epoch.media, measuredTokens: attr.mediaMeasuredTok, measuredCount: attr.mediaMeasuredCount },
    prompt: toPromptSummary(detailed),
    buckets: attr.buckets,
    steps: attr.steps,
  }
})

/** Returns a lightweight, wire-ordered provider request index without embedding message bodies. */
export const raw = Effect.fn("SessionContextUsage.raw")(function* (
  input: RawInput,
): Effect.fn.Return<RawInfo, SessionErrors.NotFoundError | SessionErrors.MessageDecodeError, Database.Service> {
  const { db } = yield* Database.Service
  const paths = yield* globalPaths()
  const includePrompt = input.includePrompt === true
  const { header, epoch } = yield* getEpoch(db, input.sessionID, paths)
  const model = epoch.lastModel ?? epoch.sessionModel
  const detailed = yield* resolvePrompt({
    db,
    sessionID: input.sessionID,
    sessionCreatedAt: header.timeCreated,
    agentID: header.agent ?? undefined,
    model,
    sessionModel: epoch.sessionModel,
    compactionSeq: epoch.compactionSeq,
    instEpochStart: header.instEpoch,
    instThroughSeq: header.instThrough,
    targetLocation: { directory: header.directory, workspaceID: header.workspaceID ?? undefined },
    rawValues: epoch.rawValues,
    includeText: includePrompt,
    paths,
  })

  const parts: RawPart[] = []
  let offsetTokens = 0
  let totalChars = 0
  const push = (part: Omit<RawPart, "index" | "offsetTokens">) => {
    const tokens = nonNegInt(part.tokens)
    const chars = nonNegInt(part.chars)
    parts.push({ index: parts.length, ...part, chars, tokens, offsetTokens })
    offsetTokens += tokens
    totalChars += chars
  }
  for (const s of detailed.system) {
    push({
      slot: "system",
      wire: s.wire,
      role: "system",
      category: s.category,
      title: s.label,
      chars: s.chars,
      tokens: s.tokens,
      ...(s.meta ? { meta: s.meta } : {}),
      ref: s.ref,
      ...(includePrompt && s.text !== undefined ? { text: s.text } : {}),
    })
  }
  if (detailed.toolCount > 0) {
    const toolsJson = includePrompt ? `[${detailed.tools.map((t) => t.text ?? "").join(",")}]` : undefined
    push({
      slot: "tools",
      wire: "tools.definitions[]",
      role: "tools",
      category: "cm_catalog",
      title: `Tool definitions (${detailed.toolCount})`,
      chars: detailed.toolChars,
      tokens: detailed.toolTokens,
      meta: `${detailed.toolCount} ${detailed.toolCount === 1 ? "tool" : "tools"}`,
      ref: { kind: "tools" },
      ...(toolsJson === undefined ? {} : { text: toolsJson }),
    })
  }
  for (const it of epoch.items) {
    if (it.kind === "part" && !it.skipRaw) {
      push({
        slot: "messages",
        wire: it.wire,
        role: it.role,
        category: it.cat,
        title: it.label,
        chars: it.chars,
        tokens: it.rawTokens ?? it.est,
        ...(it.meta ? { meta: it.meta } : {}),
        ...(it.ref ? { ref: it.ref } : {}),
      })
    } else if (it.kind === "reasoning") {
      push({
        slot: "messages",
        wire: it.wire,
        role: "assistant",
        category: "reasoning",
        title: it.label,
        chars: it.chars,
        tokens: it.est,
        ...(it.meta ? { meta: it.meta } : {}),
        ref: it.ref,
      })
    } else if (it.kind === "media" && !it.skipRaw) {
      push({
        slot: "messages",
        wire: it.wire,
        role: it.role,
        category: "media",
        title: it.label || "media",
        chars: 0,
        tokens: it.est,
        ...(it.meta ? { meta: it.meta } : {}),
        ...(it.ref ? { ref: it.ref } : {}),
      })
    }
  }
  return {
    sessionID: epoch.sessionID,
    throughSeq: epoch.throughSeq,
    source: detailed.source,
    ...(detailed.source === "captured" && detailed.capturedThroughSeq !== undefined
      ? { capturedThroughSeq: detailed.capturedThroughSeq }
      : {}),
    ...(model ? { model } : {}),
    measuredPrompt: epoch.measuredPrompt,
    messageCount: epoch.messageCount,
    totalChars,
    totalEstimatedTokens: offsetTokens,
    parts,
  }
})
