export * as SessionContextUsage from "./context-usage.js"

import { Message, SystemPart, type ContentPart, type ToolDefinition } from "@opencode/ai/effect"
import type { Entry } from "@opencode/schema/config"
import type { Instruction } from "@opencode/schema/instruction"
import type { Attachment, FileAttachment } from "@opencode/schema/prompt"
import { Provider } from "@opencode/schema/provider"
import type { SessionContextUsage as SCU } from "@opencode/schema/session-context-usage"
import { Global } from "@opencode/util/global"
import { isRecord } from "@opencode/util/record"
import { and, asc, desc, eq, gte, inArray, lte, sql } from "drizzle-orm"
import { Cause, Effect, Option, Schema } from "effect"
import { Agent } from "../agent.js"
import { CodeModeCatalog } from "../codemode/catalog.js"
import { CodeModeInstructions } from "../codemode/instructions.js"
import { Config } from "../config.js"
import { DatabaseBatch } from "../database/batch.js"
import { Database } from "../database/database.js"
import { Instructions } from "../instructions/index.js"
import { Location } from "../location.js"
import { Mime } from "../mime.js"
import { Model } from "../model.js"
import { PluginHooks } from "../plugin/hooks.js"
import { IdentityPlugin } from "../plugin/identity.js"
import { OptimizePlugin } from "../plugin/optimize.js"
import { SessionCompaction } from "./compaction.js"
import {
  type GlobalPaths,
  bucketForSource,
  classifySynthetic,
  classifyToolCall,
  estimateTokens,
  isGlobalAgentsPath,
  promptCharsPerToken,
  routeSystemUpdate,
} from "./context-usage-classify.js"
import { SessionContext } from "./context.js"
import { SessionErrors } from "./error.js"
import { SessionHistory } from "./history.js"
import { SessionHookMessage } from "./hook-message.js"
import { SessionMessage } from "./message.js"
import { toLLMMessages } from "./runner/to-llm-message.js"
import type { SessionSchema } from "./schema.js"
import type { BlobStore } from "../blob-store.js"
import { SessionBlob } from "./blob.js"
import { InstructionBlobTable, InstructionStateTable, SessionMessageTable, SessionTable } from "./sql.js"
import { SessionStored } from "./stored.js"
import { SessionSystemPrompt } from "./system-prompt.js"

type Db = Database.Interface["db"]
type RawDraft = Omit<SCU.RawPart, "index" | "offsetTokens">
type Slice = SCU.PromptPart & { wire: string; category: SCU.BucketID; ref: SCU.ItemRef }
type ResolvedPrompt = {
  source: SCU.PromptSource
  system: Slice[]
  tools: SCU.PromptPart[]
  agentID?: Agent.ID
  toolDefs: readonly ToolDefinition[]
}
type HookedMessages = {
  readonly byEntry: ReadonlyArray<readonly Message[]>
  readonly inserted: ReadonlyArray<readonly Message[]>
  readonly pruned: ReadonlySet<number>
}
type WireExtra = { gid?: string; dir?: "in" | "out"; isCm?: boolean; media?: { bytes: number; dim?: SCU.MediaDim } }
type WireItem = WireExtra & { kind: "wire"; part: RawDraft }
type StepEvent = {
  kind: "step"
  seq: number
  messageID: SessionMessage.ID
  modelKey: string
  prompt: number
  input: number
  output: number
  reasoning: number
  cacheRead: number
  cacheWrite: number
  pruned?: boolean
}
type EpochItem = WireItem | StepEvent
type MutItem = {
  id: string
  label: string
  tokens: number
  chars: number
  ref?: SCU.ItemRef
  inTok: number
  outTok: number
}
type MutBucket = { tokens: number; count: number; inTok: number; outTok: number; items: MutItem[] }

export interface Input {
  readonly sessionID: SessionSchema.ID
  readonly topItems?: number | undefined
  readonly includeText?: boolean | undefined
}
export interface RawInput {
  readonly sessionID: SessionSchema.ID
  readonly includePrompt?: boolean | undefined
}

const isToolFileRef = Schema.is(SessionStored.ToolFileRef)
const isMessageID = Schema.is(SessionMessage.ID)
const decodeModelJson = Schema.decodeUnknownOption(Schema.fromJsonString(Model.Ref))
const decodeNativeWindow = Schema.decodeUnknownOption(SessionHistory.NativeWindow)
const decodeCodeMode = Schema.decodeUnknownOption(Schema.toCodecJson(CodeModeCatalog.Catalog))
const FALLBACK_MODEL: Model.Ref = { providerID: Provider.ID.make("unknown"), id: Model.ID.make("unknown") }

const nonNeg = (v: unknown) => (typeof v === "number" && Number.isFinite(v) ? Math.max(0, Math.round(v)) : 0)
const snip = (s: string, max = 56) => s.replace(/\s+/g, " ").trim().slice(0, max)
const safeJson = (v: unknown) => {
  try {
    return JSON.stringify(v) ?? ""
  } catch {
    return ""
  }
}
const isFileEntry = (v: unknown): v is { path: string; content: string } =>
  isRecord(v) && typeof v.path === "string" && typeof v.content === "string"
const IMAGE_MIMES = new Set(["image/png", "image/jpeg", "image/gif", "image/webp"])
// Matches `isMediaAttachment` in `./runner/to-llm-message.ts` so skipped images (e.g. image/bmp) don't shift file indices.
const isMediaMime = (mime: string) => IMAGE_MIMES.has(mime) || mime === "application/pdf" || Mime.audioVideo.has(mime)
const isNative = (m: SessionMessage.MediaInfo) => m.type === "compaction" && SessionHistory.isNativeCompaction(m)
const toRole = (r: Message["role"]): SCU.RawRole => (r === "system" || r === "assistant" || r === "tool" ? r : "user")
const toolsLen = (tools: readonly SCU.PromptPart[]) =>
  tools.length === 0 ? 0 : tools.reduce((s, t) => s + t.chars, 0) + tools.length + 1
const toModelRef = (v: { id: string; providerID: string; variant?: string }): Model.Ref => ({
  id: Model.ID.make(v.id),
  providerID: Provider.ID.make(v.providerID),
  ...(v.variant ? { variant: Model.VariantID.make(v.variant) } : {}),
})
const stubFile = (file: Attachment): FileAttachment => {
  if (!("uri" in file)) return file
  const { uri, bytes: _b, width: _w, height: _h, ...rest } = file
  return { ...rest, data: isMediaMime(file.mime) ? uri : "" }
}
const stubMsg = (msg: SessionMessage.MediaInfo): SessionMessage.Info => {
  if (msg.type !== "user") return msg
  if (!msg.files) {
    const { files: _f, ...rest } = msg
    return rest
  }
  return { ...msg, files: msg.files.map(stubFile) }
}
const partChars = (p: ContentPart): number => {
  if (p.type === "text" || p.type === "reasoning") return p.text.length
  if (p.type === "compaction") return p.text?.length ?? 0
  if (p.type === "tool-call") return p.name.length + safeJson(p.input).length
  if (p.type !== "tool-result") return 0
  if (p.result.type === "content")
    return p.result.value.reduce((s, c) => s + (c.type === "text" ? c.text.length : 0), 0)
  return typeof p.result.value === "string" ? p.result.value.length : safeJson(p.result.value).length
}
const msgRef = (messageID: SessionMessage.ID, o?: { index?: number; name?: string; source?: string }): SCU.ItemRef => ({
  kind: "message",
  messageID,
  ...(o?.index !== undefined ? { index: o.index } : {}),
  ...(o?.name ? { name: o.name } : {}),
  ...(o?.source ? { source: o.source } : {}),
})
const fileRefOpts = (hit?: { file: Attachment; index: number }) =>
  hit ? { index: hit.index, ...(hit.file.name ? { name: hit.file.name } : {}) } : undefined

const resolvePrompt = Effect.fnUntraced(function* (
  sessionID: SessionSchema.ID,
  model: Model.Ref | undefined,
  directory: string,
  workspaceID: string | undefined,
  rawValues: Readonly<Record<string, Schema.Json>>,
  keep: boolean,
  paths: GlobalPaths,
): Effect.fn.Return<ResolvedPrompt> {
  const sc = Option.getOrUndefined(yield* Effect.serviceOption(SessionContext.Service))
  const loc = Option.getOrUndefined(yield* Effect.serviceOption(Location.Service))
  const mounted = loc && loc.directory === directory && loc.workspaceID === workspaceID ? sc : undefined
  const catalog = Option.getOrUndefined(yield* Effect.serviceOption(Model.Service))
  const info = model && catalog ? yield* catalog.get(model.providerID, model.id) : undefined
  const modelName = info?.name ?? model?.id
  const sel = mounted ? yield* mounted.select(sessionID).pipe(Effect.orElseSucceed(() => undefined)) : undefined

  let values = rawValues
  if (sel && Object.keys(values).length === 0) {
    const adm = yield* Instructions.read(sel.instructions).pipe(
      Effect.flatMap(Instructions.diff),
      Effect.orElseSucceed(() => undefined),
    )
    if (adm) {
      const pairs = Object.entries(adm.delta).flatMap(([k, h]) =>
        h !== "removed" && Object.hasOwn(adm.blobs, h) ? ([[k, adm.blobs[h]!]] as const) : [],
      )
      values = Object.fromEntries(pairs)
    }
  }

  const toolNames = sel
    ? sel.tools.definitions.map((t) => t.name)
    : Object.hasOwn(values, "core/codemode")
      ? ["execute"]
      : []
  const rawBase = sel?.agent.info.system ?? SessionSystemPrompt.make(toolNames)
  const baseText =
    sel?.agent.info.system || !model
      ? rawBase
      : OptimizePlugin.apply(rawBase, { id: model.id, name: modelName, family: info?.family }, toolNames)
  const baseSrc = sel?.agent.info.system
    ? `agent/${sel.agent.id}`
    : baseText !== rawBase
      ? "core/system-model"
      : "core/system"
  const system: Slice[] = []
  const add = (wire: string, source: string, label: string, category: SCU.BucketID, text: string, ref: SCU.ItemRef) => {
    const tokens = estimateTokens(text.length, promptCharsPerToken(source))
    system.push({ wire, source, label, category, chars: text.length, tokens, ref, ...(keep ? { text } : {}) })
  }
  if (baseText) {
    const label = sel?.agent.info.system
      ? `Agent prompt: ${sel.agent.id}`
      : baseText !== rawBase && model
        ? `Model system prompt (${model.id})`
        : "Base harness prompt"
    add("system[0]", baseSrc, label, "baseline", baseText, { kind: "system", source: baseSrc })
  }
  if (model && modelName) {
    const idText = IdentityPlugin.identity({ name: modelName, ref: model })
    const ref: SCU.ItemRef = { kind: "system", source: "plugin/identity" }
    add(`system[${system.length}]`, "plugin/identity", "Model identity", "baseline", idText, ref)
  }

  const slot = system.length
  const pushInstr = (key: string, text: string) => {
    if (!text) return
    const wire = `system[${slot}] · ${key}`
    if (key === "core/instructions" || key === "core/cwd-instructions") {
      for (const block of text.split(/\n\n(?=Instructions from: )/).filter(Boolean)) {
        const line = block.split("\n", 1)[0] ?? ""
        const file = line.startsWith("Instructions from: ") ? line.slice(19).trim() : ""
        const cat: SCU.BucketID = file && isGlobalAgentsPath(file, paths) ? "agents_global" : "agents_local"
        add(wire, key, file || key, cat, block, { kind: "instruction", source: key, ...(file ? { name: file } : {}) })
      }
      return
    }
    const label = key.startsWith("api/") ? key.slice(4) : key.replace(/^core\//, "")
    const ref: SCU.ItemRef = { kind: "instruction", source: key, ...(key.startsWith("api/") ? { name: label } : {}) }
    add(wire, key, label, bucketForSource(key), text, ref)
  }

  if (sel) {
    for (const part of Instructions.renderInitial(sel.instructions, values)) pushInstr(part.key, part.text)
  } else {
    for (const key of Object.keys(values).toSorted()) {
      const val = values[key]
      if (val === undefined) continue
      if (key === "core/codemode") {
        const rendered = Option.map(decodeCodeMode(val), CodeModeInstructions.render)
        if (Option.isSome(rendered)) {
          pushInstr(key, rendered.value)
          continue
        }
      }
      if (key === "core/instructions" || key === "core/cwd-instructions") {
        const files = Array.isArray(val) ? val.filter(isFileEntry) : isFileEntry(val) ? [val] : []
        if (files.length > 0) {
          pushInstr(key, files.map((f) => `Instructions from: ${f.path}\n${f.content}`).join("\n\n"))
          continue
        }
      }
      pushInstr(key, typeof val === "string" ? val : safeJson(val))
    }
  }

  const defs: readonly ToolDefinition[] = sel?.tools.definitions ?? []
  const tools = defs.flatMap((t): SCU.PromptPart[] => {
    const text = safeJson({ name: t.name, description: t.description, inputSchema: t.inputSchema })
    if (!text) return []
    const tokens = estimateTokens(text.length, 3.5)
    return [{ label: t.name, source: `tool/${t.name}`, chars: text.length, tokens, ...(keep ? { text } : {}) }]
  })
  return { source: sel ? "live" : "estimated", system, tools, agentID: sel?.agent.id, toolDefs: defs }
})

const loadInstructionBlobs = Effect.fnUntraced(function* (db: Db, initial: Instruction.Values | null | undefined) {
  const entries = initial ? Object.entries(initial) : []
  const byHash = new Map<string, Schema.Json>()
  for (const batch of DatabaseBatch.batches([...new Set(entries.map(([, h]) => h))], 1)) {
    const q = db
      .select({ hash: InstructionBlobTable.hash, value: InstructionBlobTable.value })
      .from(InstructionBlobTable)
    for (const r of yield* q.where(inArray(InstructionBlobTable.hash, batch)).all().pipe(Effect.orDie))
      if (r.value !== null) byHash.set(r.hash, r.value)
  }
  const out: Record<string, Schema.Json> = {}
  for (const [k, h] of entries) if (byHash.has(h)) out[k] = byHash.get(h)!
  return out as Readonly<Record<string, Schema.Json>>
})

const loadToolBlobMeta = Effect.fnUntraced(function* (db: Db, msgs: readonly SessionMessage.MediaInfo[]) {
  const hashes = new Set<BlobStore.Hash>()
  for (const m of msgs) {
    if (m.type !== "assistant") continue
    for (const p of m.content)
      if (p.type === "tool" && (p.state.status === "completed" || p.state.status === "error"))
        for (const c of p.state.content ?? []) if (isToolFileRef(c)) hashes.add(SessionStored.refHash(c.uri))
  }
  return yield* SessionBlob.loadMeta(db, hashes, { referencedOnly: false })
})

const hydrateRecentText = Effect.fnUntraced(function* (
  db: Db,
  sessionID: SessionSchema.ID,
  firstSeq: number,
  cmp: SessionMessage.CompactionCompleted,
) {
  const keepID = cmp.metadata?.keepID
  if (!isMessageID(keepID)) return cmp
  const recent = yield* SessionHistory.recentText(db, sessionID, keepID, firstSeq, (db, rows) =>
    SessionHistory.decodeMessageRowsWithRefs(db, rows).pipe(Effect.map((messages) => messages.map(stubMsg))),
  )
  if (recent === undefined) return cmp
  return { ...cmp, metadata: { ...cmp.metadata, recent } }
})

type PutFn = (
  category: SCU.BucketID,
  title: string,
  chars: number,
  tokens: number,
  ref?: SCU.ItemRef,
  extra?: WireExtra & { meta?: string },
) => void

const makePut =
  (items: EpochItem[], wire: string, role: SCU.RawRole): PutFn =>
  (category, title, chars, tokens, ref, extra) => {
    const { meta, ...rest } = extra ?? {}
    items.push({
      kind: "wire",
      part: {
        slot: "messages",
        wire,
        role,
        category,
        title,
        chars,
        tokens,
        ...(ref ? { ref } : {}),
        ...(meta ? { meta } : {}),
      },
      ...rest,
    })
  }

const applyContextHooks = Effect.fnUntraced(function* (input: {
  readonly hooks: PluginHooks.Interface
  readonly sessionID: SessionSchema.ID
  readonly agentID: Agent.ID
  readonly model: Model.Ref
  readonly entries: ReadonlyArray<{ seq: number; message: SessionMessage.MediaInfo }>
  readonly prompt: ResolvedPrompt
}): Effect.fn.Return<HookedMessages | undefined> {
  const byRef = new WeakMap<object, number>()
  const byContentRef = new WeakMap<object, number>()
  const byMessageID = new Map<string, number>()
  const byToolCallID = new Map<string, number>()
  const idless: Array<{ readonly owner: number; readonly role: Message["role"]; used: boolean }> = []
  const initialChars: number[] = Array.from({ length: input.entries.length }, () => 0)
  const initial: Array<ReturnType<typeof SessionHookMessage.enter>> = []

  input.entries.forEach((entry, ei) => {
    const m = entry.message
    for (const item of toLLMMessages([stubMsg(m)], input.model)) {
      initialChars[ei] = initialChars[ei]! + item.content.reduce((s, p) => s + partChars(p), 0)
      const requestMsg: SessionHookMessage.RequestMessage =
        m.metadata === undefined || item.id !== m.id ? item : { ...item, metadata: m.metadata }
      const hookMsg = SessionHookMessage.enter(requestMsg)
      byRef.set(hookMsg, ei)
      byContentRef.set(hookMsg.content, ei)
      if (item.id !== undefined) byMessageID.set(item.id, ei)
      if (item.role === "tool") {
        for (const part of item.content) {
          if (part.type === "tool-result") byToolCallID.set(part.id, ei)
        }
      }
      if (item.role !== "tool" && item.id === undefined) {
        idless.push({ owner: ei, role: item.role, used: false })
      }
      initial.push(hookMsg)
    }
  })

  const shaped = yield* Effect.suspend(() =>
    input.hooks.trigger("session", "context", {
      sessionID: input.sessionID,
      agent: input.agentID,
      model: input.model,
      system: input.prompt.system.map((s) => SystemPart.make(s.text ?? "")),
      messages: initial,
      options: {},
      tools: Object.fromEntries(
        input.prompt.toolDefs.map((t) => [
          t.name,
          { description: t.description, input: structuredClone(t.inputSchema) },
        ]),
      ),
    }),
  ).pipe(
    Effect.provideService(PluginHooks.ReadOnly, true),
    Effect.catchCause((cause) =>
      Cause.hasInterruptsOnly(cause)
        ? Effect.failCause(cause)
        : Effect.logWarning("context-usage hook failed", { sessionID: input.sessionID, cause }).pipe(
            Effect.as(undefined),
          ),
    ),
  )
  if (!shaped) return undefined

  const decoded = shaped.messages.map((rawMsg) => ({ rawMsg, msg: SessionHookMessage.fromHook(rawMsg) }))
  const owners: Array<number | undefined> = decoded.map((entry) => {
    let owner = byRef.get(entry.rawMsg) ?? byContentRef.get(entry.rawMsg.content)
    if (owner === undefined && entry.msg.role === "tool") {
      for (const part of entry.msg.content) {
        if (part.type === "tool-result") {
          owner = byToolCallID.get(part.id)
          if (owner !== undefined) break
        }
      }
    }
    if (owner === undefined && entry.msg.id !== undefined) owner = byMessageID.get(entry.msg.id)
    if (owner !== undefined && entry.msg.id === undefined && entry.msg.role !== "tool") {
      const slot = idless.find((item) => !item.used && item.owner === owner && item.role === entry.msg.role)
      if (slot) slot.used = true
    }
    return owner
  })

  // Pass 2: match immutably cloned id-less entries (system, model-switched, native compaction) between anchored neighbors.
  for (let i = 0; i < decoded.length; i++) {
    if (owners[i] !== undefined) continue
    const msg = decoded[i]!.msg
    if (msg.id !== undefined || msg.role === "tool") continue
    let prev = -1
    for (let j = i - 1; j >= 0; j--) {
      if (owners[j] !== undefined) {
        prev = owners[j]!
        break
      }
    }
    let next = input.entries.length
    for (let j = i + 1; j < decoded.length; j++) {
      if (owners[j] !== undefined) {
        next = owners[j]!
        break
      }
    }
    const slot = idless.find((item) => !item.used && item.role === msg.role && item.owner >= prev && item.owner <= next)
    if (slot) {
      slot.used = true
      owners[i] = slot.owner
    }
  }

  const byEntry: Message[][] = Array.from({ length: input.entries.length }, () => [])
  const inserted: Message[][] = Array.from({ length: input.entries.length + 1 }, () => [])
  let nextSlot = 0

  for (let i = 0; i < decoded.length; i++) {
    const owner = owners[i]
    const msg = decoded[i]!.msg
    if (owner === undefined) {
      inserted[nextSlot]!.push(msg)
      continue
    }
    byEntry[owner]!.push(msg)
    if (owner + 1 > nextSlot) nextSlot = owner + 1
  }

  const pruned = new Set<number>()
  for (let ei = 0; ei < input.entries.length; ei++) {
    const afterChars = byEntry[ei]!.reduce((s, wm) => s + wm.content.reduce((cs, p) => cs + partChars(p), 0), 0)
    if (afterChars < initialChars[ei]!) pruned.add(ei)
  }
  return { byEntry, inserted, pruned }
})

function projectMessages(
  entries: ReadonlyArray<{ seq: number; message: SessionMessage.MediaInfo }>,
  targetModel: Model.Ref,
  toolBlobs: ReadonlyMap<string, SessionBlob.Meta>,
  paths: GlobalPaths,
  hooked?: HookedMessages,
): EpochItem[] {
  const items: EpochItem[] = []
  let mi = 0
  let prunedSinceStep = false

  const emitInserted = (messages: readonly Message[] | undefined) => {
    if (!messages) return
    for (const wm of messages) {
      const role = toRole(wm.role)
      const chars = wm.content.reduce((s, p) => s + partChars(p), 0)
      if (chars > 0) {
        const preview = snip(Message.text(wm))
        makePut(items, `messages[${mi}]`, role)(
          role === "system" ? "notices" : "chat",
          preview || (role === "system" ? "Hook system message" : "Hook message"),
          chars,
          estimateTokens(chars),
        )
      }
      mi += 1
    }
  }

  for (let ei = 0; ei < entries.length; ei++) {
    emitInserted(hooked?.inserted[ei])
    const entry = entries[ei]!
    const seq = entry.seq
    const m = entry.message
    if (m.type === "assistant" && m.tokens) {
      const t = m.tokens
      const prompt = nonNeg(SessionCompaction.promptTokens(t))
      if (prompt > 0) {
        items.push({
          kind: "step",
          seq,
          messageID: m.id,
          modelKey: `${m.model.providerID}/${m.model.id}`,
          prompt,
          input: nonNeg(t.input),
          output: nonNeg(t.output),
          reasoning: nonNeg(t.reasoning),
          cacheRead: nonNeg(t.cache.read),
          cacheWrite: nonNeg(t.cache.write),
          ...(prunedSinceStep ? { pruned: true } : {}),
        })
        prunedSinceStep = false
      }
    }
    if (hooked?.pruned.has(ei)) prunedSinceStep = true
    const wired = hooked ? hooked.byEntry[ei]! : toLLMMessages([stubMsg(m)], targetModel)
    if (wired.length === 0) continue

    if (m.type === "user") {
      const wm = wired[0]!
      const skills = (m.skills ?? []).map((s, index) => ({ s, index })).filter((x) => x.s.text !== undefined)
      const seen = new Map<string, Set<string>>()
      const files = (m.files ?? []).flatMap((file, index) => {
        if (isMediaMime(file.mime) && file.source.type === "inline" && file.mention?.text) {
          const meta = JSON.stringify([file.mime, file.name ?? null, file.description ?? null, file.mention.text])
          const payload = "uri" in file ? file.uri : file.data
          const set = seen.get(meta) ?? new Set<string>()
          if (set.has(payload)) return []
          set.add(payload)
          seen.set(meta, set)
        }
        return [{ file, index }]
      })
      let fi = 0
      const pick = (pred: (f: Attachment) => boolean, adv: boolean) => {
        let k = fi
        while (k < files.length && !pred(files[k]!.file)) k += 1
        const entry = files[k]
        if (adv) fi = entry ? k + 1 : k
        return entry
      }
      wm.content.forEach((p, pi) => {
        const put = makePut(
          items,
          wm.content.length > 1 ? `messages[${mi}].content[${pi}]` : `messages[${mi}]`,
          toRole(wm.role),
        )
        if (pi < skills.length && p.type === "text") {
          const { s, index } = skills[pi]!
          put("skills", s.name, p.text.length, estimateTokens(p.text.length), msgRef(m.id, { index, name: s.name }))
        } else if (m.text !== "" && pi === skills.length && p.type === "text") {
          put("chat", snip(m.text) || "User message", p.text.length, estimateTokens(p.text.length), msgRef(m.id))
        } else if (p.type === "text" && p.text.startsWith("\n\nAttached ")) {
          const hit = pick((f) => f.mime === "text/plain" || f.mime === "application/x-directory", true)
          const chars = p.text.length + (hit && "uri" in hit.file ? (hit.file.bytes ?? 0) : 0)
          put("files", hit?.file.name || "attachment", chars, estimateTokens(chars), msgRef(m.id, fileRefOpts(hit)))
        } else if (p.type === "text") {
          const hit = pick((f) => isMediaMime(f.mime), false)
          put(
            "files",
            hit?.file.name || snip(p.text) || "attachment",
            p.text.length,
            estimateTokens(p.text.length),
            msgRef(m.id, fileRefOpts(hit)),
          )
        } else if (p.type === "media") {
          const hit = pick((f) => isMediaMime(f.mime), true)
          const f = hit?.file
          const mime = f?.mime ?? p.media.mediaType
          const isRef = f !== undefined && "uri" in f
          const bytes = f ? (isRef ? (f.bytes ?? 0) : Math.round(f.data.length * 0.75)) : 0
          const b64Len = f ? (isRef ? (bytes > 0 ? Math.ceil((bytes * 4) / 3) : f.uri.length) : f.data.length) : 0
          const dim = isRef && f.width && f.height ? { width: f.width, height: f.height, mime } : undefined
          const name = f?.name ?? p.filename
          const ref = msgRef(m.id, { ...(hit ? { index: hit.index } : {}), ...(name ? { name } : {}) })
          put("media", name || mime, 0, SessionCompaction.estimateMedia(mime, b64Len), ref, {
            meta: mime,
            media: { bytes, ...(dim ? { dim } : {}) },
          })
        }
      })
    } else if (m.type === "synthetic") {
      const put = makePut(items, `messages[${mi}]`, toRole(wired[0]!.role))
      const text = Message.text(wired[0]!)
      const slices = classifySynthetic(text === m.text ? m : { ...m, text }, paths)
      slices.forEach((s, i) =>
        put(s.cat, s.label, s.chars, s.est, msgRef(m.id, slices.length > 1 ? { index: i } : undefined)),
      )
    } else if (m.type === "system") {
      const put = makePut(items, `messages[${mi}]`, toRole(wired[0]!.role))
      const text = Message.text(wired[0]!)
      for (const s of routeSystemUpdate(text === m.text ? m : { ...m, text }))
        put(
          s.cat,
          m.description || s.source || "system update",
          s.chars,
          s.est,
          msgRef(m.id, s.source ? { source: s.source } : undefined),
        )
    } else if (m.type === "skill") {
      const chars = wired[0]!.content.reduce((s, p) => s + partChars(p), 0)
      makePut(items, `messages[${mi}]`, toRole(wired[0]!.role))(
        "skills",
        m.name,
        chars,
        estimateTokens(chars),
        msgRef(m.id, { name: m.name }),
      )
    } else if (m.type === "shell") {
      const chars = wired[0]!.content.reduce((s, p) => s + partChars(p), 0)
      makePut(items, `messages[${mi}]`, toRole(wired[0]!.role))(
        "shell",
        snip(m.command, 48) || "shell",
        chars,
        estimateTokens(chars, 3.5),
        msgRef(m.id),
      )
    } else if (m.type === "location-switched" || m.type === "model-switched") {
      const chars = wired[0]!.content.reduce((s, p) => s + partChars(p), 0)
      const label = m.type === "location-switched" ? m.location.directory : "Effort change"
      makePut(items, `messages[${mi}]`, toRole(wired[0]!.role))(
        "notices",
        label,
        chars,
        estimateTokens(chars),
        msgRef(m.id),
      )
    } else if (m.type === "compaction") {
      const nat = isNative(m)
      wired.forEach((wm, wi) => {
        const chars = wm.content.reduce((s, p) => s + partChars(p), 0)
        // Summary prose averages ~4.0 chars/tok; `<recent-context>` serializes dense tool JSON/code (~3.1).
        const recentLen = typeof m.metadata?.recent === "string" ? m.metadata.recent.length : 0
        const summaryTok =
          recentLen > 0 && recentLen < chars
            ? estimateTokens(chars - recentLen) + estimateTokens(recentLen, 3.1)
            : estimateTokens(chars, recentLen > 0 ? 3.1 : 4.0)
        const tok = nat ? wm.content.reduce((s, p) => s + SessionCompaction.estimatePart(p), 0) : summaryTok
        const ref: SCU.ItemRef = { kind: "compaction", messageID: m.id, ...(wired.length > 1 ? { index: wi } : {}) }
        makePut(items, `messages[${mi + wi}]`, toRole(wm.role))(
          "compaction",
          nat ? "Native compaction window" : "Compaction checkpoint",
          chars,
          tok,
          ref,
        )
      })
    } else if (m.type === "assistant") {
      const tools = new Map(
        m.content.filter((p): p is SessionMessage.AssistantTool => p.type === "tool").map((t) => [t.id, t]),
      )
      const rsnParts = wired.reduce((n, wm) => n + wm.content.filter((p) => p.type === "reasoning").length, 0)
      const rsnTok = m.tokens ? nonNeg(m.tokens.reasoning) : 0
      let rsnSeen = 0
      const metaOf = (id: string) => {
        const t = tools.get(id)
        return t && (t.state.status === "completed" || t.state.status === "error") ? t.state.metadata : undefined
      }
      wired.forEach((wm, wi) => {
        const role = toRole(wm.role)
        wm.content.forEach((p, pi) => {
          const put = makePut(
            items,
            wm.content.length > 1 ? `messages[${mi + wi}].content[${pi}]` : `messages[${mi + wi}]`,
            role,
          )
          if (p.type === "text") {
            put("chat", snip(p.text) || "Assistant reply", p.text.length, estimateTokens(p.text.length), {
              kind: "part",
              messageID: m.id,
              index: pi,
            })
          } else if (p.type === "reasoning") {
            const tok =
              rsnTok > 0 && rsnParts > 0
                ? Math.floor(rsnTok / rsnParts) + (rsnSeen++ < rsnTok % rsnParts ? 1 : 0)
                : estimateTokens(p.text.length)
            put("reasoning", p.text ? snip(p.text) || "Reasoning" : "Encrypted thinking", p.text.length, tok, {
              kind: "part",
              messageID: m.id,
              index: pi,
              name: "reasoning",
            })
          } else if (p.type === "tool-call") {
            const cls = classifyToolCall(p.name, p.input, metaOf(p.id))
            const chars = p.name.length + safeJson(p.input).length
            const ref: SCU.ItemRef = { kind: "part", messageID: m.id, partID: p.id, toolName: p.name }
            put(cls.cat, cls.label, chars, estimateTokens(chars, 3.5), ref, {
              gid: `${m.id}:${p.id}`,
              dir: "in",
              isCm: cls.isCm,
            })
          } else if (p.type === "tool-result") {
            const cls = classifyToolCall(p.name, tools.get(p.id)?.state.input, metaOf(p.id))
            const ref: SCU.ItemRef = { kind: "part", messageID: m.id, partID: p.id, toolName: p.name }
            let textChars = 0
            if (p.result.type === "content") {
              p.result.value.forEach((c, ci) => {
                if (c.type === "text") {
                  textChars += c.text.length
                  return
                }
                const blob = isToolFileRef(c) ? toolBlobs.get(SessionStored.refHash(c.uri)) : undefined
                const comma = !blob && c.uri.startsWith("data:") ? c.uri.indexOf(",") : -1
                const b64Len = blob
                  ? blob.bytes > 0
                    ? Math.ceil((blob.bytes * 4) / 3)
                    : c.uri.length
                  : comma >= 0
                    ? c.uri.length - comma - 1
                    : c.uri.length
                const bytes = blob ? blob.bytes : comma >= 0 ? Math.round(b64Len * 0.75) : 0
                const mime = blob?.mime || c.mime
                const tok = SessionCompaction.estimateMedia(mime, b64Len)
                if (tok <= 0) return
                const dim = blob?.width && blob?.height ? { width: blob.width, height: blob.height, mime } : undefined
                put(
                  "media",
                  c.name || mime,
                  0,
                  tok,
                  { ...ref, index: ci, ...(c.name ? { name: c.name } : {}) },
                  { meta: mime, media: { bytes, ...(dim ? { dim } : {}) } },
                )
              })
            } else {
              const v = p.result.value
              textChars = typeof v === "string" ? v.length : safeJson(v).length
            }
            if (textChars > 0)
              put(cls.cat, cls.label, textChars, estimateTokens(textChars, 3.5), ref, {
                gid: `${m.id}:${p.id}`,
                dir: "out",
                isCm: cls.isCm,
              })
          }
        })
      })
    }
    if (m.type === "compaction" || m.type === "assistant") {
      mi += wired.length
      continue
    }
    mi += 1
    if (wired.length > 1) emitInserted(wired.slice(1))
  }
  emitInserted(hooked?.inserted[entries.length])
  return items
}

// Single-pass unscaled attribution stopped at the last measured assistant step so `buckets` and `estimatedTotal`
// match the prompt sent to `lastStep`. Note: `toLLMMessages` preserves same-model reasoning across turns, though
// some providers drop prior-turn reasoning server-side on a new user turn.
function attributeEpoch(items: readonly EpochItem[], prompt: ResolvedPrompt, topItems: number) {
  const buckets = new Map<SCU.BucketID, MutBucket>()
  const getB = (id: SCU.BucketID) => {
    let b = buckets.get(id)
    if (!b) buckets.set(id, (b = { tokens: 0, count: 0, inTok: 0, outTok: 0, items: [] }))
    return b
  }
  prompt.system.forEach((s, i) => {
    if (s.tokens <= 0) return
    const b = getB(s.category)
    b.tokens += s.tokens
    b.count += 1
    b.items.push({
      id: `sys:${i}:${s.source}`,
      label: s.label,
      tokens: s.tokens,
      chars: s.chars,
      ref: s.ref,
      inTok: 0,
      outTok: 0,
    })
  })
  if (prompt.tools.length > 0) {
    const chars = toolsLen(prompt.tools)
    const tokens = estimateTokens(chars, 3.5)
    if (tokens > 0) {
      const b = getB("cm_catalog")
      b.tokens += tokens
      b.count += 1
      b.items.push({
        id: "tools",
        label: `Tool definitions (${prompt.tools.length})`,
        tokens,
        chars,
        ref: { kind: "tools" },
        inTok: 0,
        outTok: 0,
      })
    }
  }

  const lastIdx = items.findLastIndex((e) => e.kind === "step")
  const merged = new Map<string, MutItem>()
  const steps: SCU.Step[] = []
  const pending = new Map<SCU.BucketID, number>()
  let pendingEvs: WireItem[] = []
  const dims: SCU.MediaDim[] = []
  let top = { tok: -1, label: "" }
  let prevPrompt: number | undefined
  let prevModelKey: string | undefined
  let lastStep: StepEvent | undefined
  let totIn = 0
  let totCr = 0
  let totCw = 0
  let misses = 0
  let mediaCount = 0
  let mediaBytes = 0
  let seq = 0

  const commit = (ev: WireItem, tokens: number) => {
    if (tokens <= 0) return
    const { category, title, chars, ref } = ev.part
    const b = getB(category)
    b.tokens += tokens
    if (ev.isCm && ev.dir === "in") b.inTok += tokens
    if (ev.isCm && ev.dir === "out") b.outTok += tokens
    const hit = ev.gid ? merged.get(ev.gid) : undefined
    if (hit) {
      hit.tokens += tokens
      hit.chars += chars
      if (ev.dir === "in") hit.inTok += tokens
      if (ev.dir === "out") hit.outTok += tokens
    } else {
      const it: MutItem = {
        id: ev.gid ?? `item:${++seq}`,
        label: title,
        tokens,
        chars,
        ...(ref ? { ref } : {}),
        inTok: ev.dir === "in" ? tokens : 0,
        outTok: ev.dir === "out" ? tokens : 0,
      }
      b.count += 1
      b.items.push(it)
      if (ev.gid) merged.set(ev.gid, it)
    }
    pending.set(category, (pending.get(category) ?? 0) + tokens)
    if (tokens > top.tok) top = { tok: tokens, label: title }
  }

  for (const ev of items.slice(0, lastIdx >= 0 ? lastIdx + 1 : items.length)) {
    if (ev.kind === "wire") {
      if (ev.media) {
        mediaCount += 1
        mediaBytes += ev.media.bytes
        if (ev.media.dim) dims.push(ev.media.dim)
      }
      if (ev.part.tokens > 0) pendingEvs.push(ev)
      continue
    }
    const modelChanged = prevModelKey !== undefined && prevModelKey !== ev.modelKey
    const isFirst = prevPrompt === undefined || modelChanged
    const delta = isFirst ? ev.prompt : ev.prompt - prevPrompt!
    // When a provider drops prior-turn thinking on a new user turn, prompt tokens drop sharply.
    if (!isFirst && delta < 0) {
      const rsn = buckets.get("reasoning")
      if (rsn && rsn.tokens > 0) {
        const keep = Math.max(0, rsn.tokens + delta)
        const scale = keep / rsn.tokens
        rsn.tokens = keep
        for (const it of rsn.items) it.tokens = Math.round(it.tokens * scale)
        rsn.items = rsn.items.filter((it) => it.tokens > 0)
        rsn.count = rsn.items.length
      }
    }
    // Auto-calibrate each post-initial step's pending items to the exact provider prompt delta
    // when the ratio is plausible (handles Claude/Gemini/GPT tokenizers and media without model tables).
    const estSum = pendingEvs.reduce((s, e) => s + e.part.tokens, 0)
    const ratio = !isFirst && delta > 0 && estSum > 0 ? delta / estSum : 1
    const useDelta = !isFirst && delta > 0 && estSum > 0 && ratio >= 0.3 && ratio <= (ev.pruned ? 1.0 : 3.0)
    let rem = delta
    pendingEvs.forEach((pe, idx) => {
      const tok = useDelta
        ? idx === pendingEvs.length - 1
          ? Math.max(0, rem)
          : Math.round(pe.part.tokens * ratio)
        : pe.part.tokens
      rem -= tok
      commit(pe, tok)
    })
    let primary: SCU.BucketID | undefined
    let best = -1
    for (const [cat, tok] of pending) if (tok > best) [primary, best] = [cat, tok]
    if (!primary && isFirst && prompt.system.length > 0) primary = "baseline"
    const label = (top.label || (isFirst ? "initial request" : "continuation")).slice(0, 64)
    const { kind: _k, modelKey: _m, pruned: _p, ...nums } = ev
    steps.push({
      ...nums,
      delta,
      ...(primary ? { primary } : {}),
      label,
    })
    totIn += ev.input
    totCr += ev.cacheRead
    totCw += ev.cacheWrite
    if (steps.length > 1 && !modelChanged && ev.prompt > 0 && ev.cacheRead / ev.prompt < 0.5) misses += 1
    prevPrompt = ev.prompt
    prevModelKey = ev.modelKey
    lastStep = ev
    pending.clear()
    pendingEvs = []
    top = { tok: -1, label: "" }
  }
  // If session has no measured assistant step yet, commit raw estimated items as-is.
  if (lastIdx < 0) for (const pe of pendingEvs) commit(pe, pe.part.tokens)

  const built: SCU.Bucket[] = [...buckets.entries()]
    .filter(([, b]) => b.tokens > 0)
    .map(([id, b]) => ({
      id,
      tokens: b.tokens,
      count: b.count,
      ...(id === "codemode" && b.inTok > 0 ? { inTok: b.inTok } : {}),
      ...(id === "codemode" && b.outTok > 0 ? { outTok: b.outTok } : {}),
      items: b.items
        .toSorted((a, c) => c.tokens - a.tokens)
        .slice(0, topItems)
        .map(
          ({ inTok, outTok, ...r }): SCU.BucketItem => ({
            ...r,
            ...(id === "codemode" && inTok > 0 ? { inTok } : {}),
            ...(id === "codemode" && outTok > 0 ? { outTok } : {}),
          }),
        ),
    }))
    .toSorted((a, b) => b.tokens - a.tokens)

  const last = {
    input: lastStep?.input ?? 0,
    cacheRead: lastStep?.cacheRead ?? 0,
    cacheWrite: lastStep?.cacheWrite ?? 0,
  }
  return {
    lastStep,
    estimatedTotal: built.reduce((s, b) => s + b.tokens, 0),
    buckets: built,
    steps: steps.slice(-200),
    media: { count: mediaCount, bytes: mediaBytes, ...(dims.length > 0 ? { dims } : {}) },
    cache: { last, session: { input: totIn, cacheRead: totCr, cacheWrite: totCw }, misses },
  }
}

const resolveWindowLimits = Effect.fnUntraced(function* (modelRef: Model.Ref | undefined) {
  const models = modelRef ? Option.getOrUndefined(yield* Effect.serviceOption(Model.Service)) : undefined
  const info = modelRef && models ? yield* models.get(modelRef.providerID, modelRef.id) : undefined
  const limit = info ? nonNeg(SessionCompaction.inputWindow(info.limit)) : 0
  if (!info || limit <= 0) return { limit: 0 }
  const cfg = Option.getOrUndefined(yield* Effect.serviceOption(Config.Service))
  let buffer: SessionCompaction.Settings["buffer"]
  if (cfg) {
    for (const e of (yield* cfg.entries()) as readonly Entry[])
      if (e.type === "document" && e.info.compaction?.buffer !== undefined) buffer = e.info.compaction.buffer
  }
  const ceiling = SessionCompaction.calculateCeiling(info.limit, buffer)
  if (!Number.isFinite(ceiling)) return { limit }
  const compactionTrigger = Math.max(0, Math.min(limit, Math.round(ceiling)))
  return { limit, compactionTrigger, reserve: Math.max(0, limit - compactionTrigger) }
})

const loadAndPrepare = Effect.fnUntraced(function* (sessionID: SessionSchema.ID, includeText: boolean) {
  const { db } = yield* Database.Service
  const g = Option.getOrUndefined(yield* Effect.serviceOption(Global.Service))
  const paths: GlobalPaths = { home: g?.home ?? "", config: g?.config ?? "" }

  const header = yield* db
    .select({
      directory: SessionTable.directory,
      workspaceID: SessionTable.workspace_id,
      agent: SessionTable.agent,
      model: SessionTable.model,
      epochStart: InstructionStateTable.epoch_start,
      initialValues: InstructionStateTable.initial_values,
    })
    .from(SessionTable)
    .leftJoin(InstructionStateTable, eq(InstructionStateTable.session_id, SessionTable.id))
    .where(eq(SessionTable.id, sessionID))
    .get()
    .pipe(Effect.orDie)
  if (!header) return yield* new SessionErrors.NotFoundError({ sessionID })

  const byS = eq(SessionMessageTable.session_id, sessionID)
  const modelCol = sql<string | null>`json_extract(${SessionMessageTable.data}, '$.model')`
  const nativeCol = sql<number>`coalesce(json_extract(${SessionMessageTable.data}, '$.native.messages'), json_extract(${SessionMessageTable.data}, '$.providerContext')) is not null`
  const completedComp = and(
    byS,
    eq(SessionMessageTable.type, "compaction"),
    sql`json_extract(${SessionMessageTable.data}, '$.status') = 'completed'`,
  )
  const maxRow = yield* db
    .select({ maxSeq: sql<number | null>`max(${SessionMessageTable.seq})` })
    .from(SessionMessageTable)
    .where(byS)
    .get()
    .pipe(Effect.orDie)
  const watermark = maxRow?.maxSeq
  const hi = watermark !== null && watermark !== undefined ? lte(SessionMessageTable.seq, watermark) : undefined
  const [lastAsst, compRows] =
    hi === undefined
      ? [undefined, []]
      : yield* Effect.all(
          [
            db
              .select({ model: modelCol })
              .from(SessionMessageTable)
              .where(and(byS, hi, eq(SessionMessageTable.type, "assistant")))
              .orderBy(desc(SessionMessageTable.seq))
              .limit(1)
              .get()
              .pipe(Effect.orDie),
            db
              .select({ seq: SessionMessageTable.seq, model: modelCol, isNative: nativeCol })
              .from(SessionMessageTable)
              .where(and(completedComp, hi))
              .orderBy(desc(SessionMessageTable.seq))
              .all()
              .pipe(Effect.orDie),
          ],
          { concurrency: "unbounded" },
        )

  const model =
    (lastAsst?.model ? Option.getOrUndefined(decodeModelJson(lastAsst.model)) : undefined) ??
    (header.model ? toModelRef(header.model) : undefined)
  const sameModel = (m: Model.Ref | undefined) => !model || (m?.providerID === model.providerID && m.id === model.id)
  const canReplay = (m: SessionMessage.MediaInfo) =>
    !(m.type === "compaction" && SessionHistory.isNativeCompaction(m)) ||
    (sameModel(m.model) && Option.isSome(decodeNativeWindow(m.native.messages)))
  const bounds = [
    ...compRows
      .filter((r) => !r.isNative || sameModel(r.model ? Option.getOrUndefined(decodeModelJson(r.model)) : undefined))
      .map((r) => r.seq),
    undefined,
  ]

  let active: Array<{ seq: number; message: SessionMessage.MediaInfo }> = []
  for (const bound of bounds) {
    if (hi === undefined) break
    const where = bound === undefined ? and(byS, hi) : and(byS, gte(SessionMessageTable.seq, bound), hi)
    const rows = yield* db
      .select()
      .from(SessionMessageTable)
      .where(where)
      .orderBy(asc(SessionMessageTable.seq))
      .all()
      .pipe(Effect.orDie)
    const decoded = yield* SessionHistory.decodeMessageRowsWithRefs(db, rows)
    if (bound !== undefined && (!decoded[0] || !canReplay(decoded[0]))) continue
    active = rows.map((row, i) => ({ seq: row.seq, message: decoded[i]! }))
    break
  }
  const first = active[0]
  if (first?.message.type === "compaction" && first.message.status === "completed")
    active[0] = { ...first, message: yield* hydrateRecentText(db, sessionID, first.seq, first.message) }

  const native = active.findLast((e) => isNative(e.message))
  const epochStart = header.epochStart ?? Number.POSITIVE_INFINITY
  const visible = active.filter(
    (e) =>
      !(e.message.type === "system" && native && e.seq < native.seq) &&
      !(e.message.type === "system" && e.message.metadata?.notice === "instructions" && e.seq < epochStart) &&
      canReplay(e.message),
  )

  const [rawValues, toolBlobs] = yield* Effect.all(
    [
      loadInstructionBlobs(db, header.initialValues),
      loadToolBlobMeta(
        db,
        visible.map((e) => e.message),
      ),
    ],
    { concurrency: "unbounded" },
  )
  const targetModel = model ?? FALLBACK_MODEL
  const hooks = Option.getOrUndefined(yield* Effect.serviceOption(PluginHooks.Service))
  const loc = Option.getOrUndefined(yield* Effect.serviceOption(Location.Service))
  const hasHooks =
    hooks !== undefined &&
    loc !== undefined &&
    loc.directory === header.directory &&
    loc.workspaceID === (header.workspaceID ?? undefined) &&
    (yield* hooks.has("session", "context", targetModel.providerID))
  const prompt = yield* resolvePrompt(
    sessionID,
    model,
    header.directory,
    header.workspaceID ?? undefined,
    rawValues,
    includeText || hasHooks,
    paths,
  )
  const hooked = hasHooks
    ? yield* applyContextHooks({
        hooks,
        sessionID,
        agentID: prompt.agentID ?? header.agent ?? Agent.defaultID,
        model: targetModel,
        entries: visible,
        prompt,
      })
    : undefined
  const items = projectMessages(visible, targetModel, toolBlobs, paths, hooked)
  const lastStep = items.findLast((e): e is StepEvent => e.kind === "step")
  return {
    sessionID,
    throughSeq: nonNeg(maxRow?.maxSeq),
    compactionCount: compRows.length,
    model,
    prompt,
    items,
    measuredPrompt: lastStep?.prompt ?? 0,
  }
})

export const get = Effect.fn("SessionContextUsage.get")(function* (
  input: Input,
): Effect.fn.Return<SCU.Info, SessionErrors.NotFoundError | SessionErrors.MessageDecodeError, Database.Service> {
  const p = yield* loadAndPrepare(input.sessionID, input.includeText === true)
  const limits = yield* resolveWindowLimits(p.model)
  const attr = attributeEpoch(p.items, p.prompt, input.topItems ?? 12)
  const system = p.prompt.system.map(({ label, source, chars, tokens, text }) => ({
    label,
    source,
    chars,
    tokens,
    ...(input.includeText === true && text !== undefined ? { text } : {}),
  }))
  const tools = p.prompt.tools.map((t) => ({
    label: t.label,
    source: t.source,
    chars: t.chars,
    tokens: t.tokens,
    ...(input.includeText === true && t.text !== undefined ? { text: t.text } : {}),
  }))
  const window: SCU.Window = {
    measured: attr.lastStep?.prompt ?? 0,
    ...limits,
    lastOutput: attr.lastStep?.output ?? 0,
    lastReasoning: attr.lastStep?.reasoning ?? 0,
    ...(p.model ? { model: p.model } : {}),
  }
  return {
    sessionID: p.sessionID,
    throughSeq: p.throughSeq,
    compacted: p.compactionCount > 0,
    compactionCount: p.compactionCount,
    estimatedTotal: attr.estimatedTotal,
    window,
    cache: attr.cache,
    media: attr.media,
    prompt: { source: p.prompt.source, system, tools },
    buckets: attr.buckets,
    steps: attr.steps,
  }
})

/** Returns a lightweight, wire-ordered provider request index without embedding message bodies. */
export const raw = Effect.fn("SessionContextUsage.raw")(function* (
  input: RawInput,
): Effect.fn.Return<SCU.RawInfo, SessionErrors.NotFoundError | SessionErrors.MessageDecodeError, Database.Service> {
  const keep = input.includePrompt === true
  const p = yield* loadAndPrepare(input.sessionID, keep)
  const parts: SCU.RawPart[] = []
  let offsetTokens = 0
  const push = (draft: RawDraft) => {
    const tokens = nonNeg(draft.tokens)
    parts.push({ index: parts.length, ...draft, chars: nonNeg(draft.chars), tokens, offsetTokens })
    offsetTokens += tokens
  }
  for (const s of p.prompt.system)
    push({
      slot: "system",
      wire: s.wire,
      role: "system",
      category: s.category,
      title: s.label,
      chars: s.chars,
      tokens: s.tokens,
      ref: s.ref,
      ...(keep && s.text !== undefined ? { text: s.text } : {}),
    })
  if (p.prompt.tools.length > 0) {
    const n = p.prompt.tools.length
    const text = keep
      ? `[${p.prompt.tools
          .map((t) => t.text)
          .filter(Boolean)
          .join(",")}]`
      : undefined
    const chars = text !== undefined ? text.length : toolsLen(p.prompt.tools)
    push({
      slot: "tools",
      wire: "tools.definitions[]",
      role: "tools",
      category: "cm_catalog",
      title: `Tool definitions (${n})`,
      chars,
      tokens: estimateTokens(chars, 3.5),
      meta: `${n} ${n === 1 ? "tool" : "tools"}`,
      ref: { kind: "tools" },
      ...(text !== undefined ? { text } : {}),
    })
  }
  for (const it of p.items) if (it.kind === "wire") push(it.part)
  return {
    sessionID: p.sessionID,
    throughSeq: p.throughSeq,
    source: p.prompt.source,
    ...(p.model ? { model: p.model } : {}),
    measuredPrompt: p.measuredPrompt,
    parts,
  }
})
