import { createHash } from "node:crypto"
import type { LLMRequest, SystemPart, ToolEntry } from "@opencode/ai/effect"
import type { Agent } from "@opencode/schema/agent"
import type { BucketID, ItemRef, Prompt, PromptPart, PromptSource } from "@opencode/schema/session-context-usage"
import { Effect, Option, Schema } from "effect"
import { CodeModeInstructions } from "../codemode/instructions.js"
import { InstructionDiscovery } from "../instruction-discovery.js"
import { AgentInstructions } from "../instructions/agent.js"
import { InstructionBuiltIns } from "../instructions/builtins.js"
import { Instructions } from "../instructions/index.js"
import { Location } from "../location.js"
import { MachineInstructions } from "../machine/instructions.js"
import { McpInstructions } from "../mcp/instructions.js"
import { Model } from "../model.js"
import { IdentityPlugin } from "../plugin/identity.js"
import { OptimizePlugin } from "../plugin/optimize.js"
import { ReferenceInstructions } from "../reference/instructions.js"
import { SkillInstructions } from "../skill/instructions.js"
import { SessionCompaction } from "./compaction.js"
import { SessionContext } from "./context.js"
import { type GlobalPaths, describeSource, estimateTokens, isGlobalAgentsPath, shortPath, snippet } from "./context-usage-classify.js"
import { SessionCwdInstructions } from "./cwd-instructions.js"
import { InstructionEntry } from "./instruction-entry.js"
import type { SessionMessage } from "./message.js"
import type { SessionSchema } from "./schema.js"
import { SessionSystemPrompt } from "./system-prompt.js"

const MAX_SESSIONS = 256
const MAX_BLOBS = 512
const DEFAULT_COLD_TOOLS = ["read", "write", "edit", "shell"]

const decodeWith =
  <A>(codec: Schema.Codec<A, Schema.Json>, render: (v: A) => string) =>
  (raw: Schema.Json) =>
    Option.getOrUndefined(Option.map(Schema.decodeUnknownOption(codec)(raw), render))

const decodeDiscovery = Schema.decodeUnknownOption(InstructionDiscovery.codec)
const decodeCwd = Schema.decodeUnknownOption(SessionCwdInstructions.codec)
const decodeAgent = Schema.decodeUnknownOption(AgentInstructions.codec)

const COLD_RENDERERS: Readonly<Record<string, (v: Schema.Json) => string | undefined>> = {
  "core/codemode": decodeWith(CodeModeInstructions.codec, CodeModeInstructions.render),
  "core/codemode-agents": (v) => (typeof v === "string" ? v : undefined),
  "core/mcp-guidance": decodeWith(McpInstructions.codec, McpInstructions.render),
  "core/reference-guidance": decodeWith(ReferenceInstructions.codec, ReferenceInstructions.render),
  "core/skill-guidance": decodeWith(SkillInstructions.codec, SkillInstructions.render),
  "core/machines/v2": decodeWith(MachineInstructions.codec, MachineInstructions.render),
  "core/instructions": decodeWith(InstructionDiscovery.codec, InstructionDiscovery.render),
  "core/cwd-instructions": decodeWith(SessionCwdInstructions.codec, SessionCwdInstructions.render),
  "core/date": (v) => (typeof v === "string" ? InstructionBuiltIns.renderDate(v) : undefined),
  "core/environment": (v) => (typeof v === "string" ? InstructionBuiltIns.renderEnvironment(v) : undefined),
  "core/agent": (v) => Option.getOrUndefined(Option.map(decodeAgent(v), AgentInstructions.render)) ?? (typeof v === "string" ? v : undefined),
}

interface CapturedSlice {
  readonly wire: string
  readonly label: string
  readonly source: string
  readonly category: BucketID
  readonly chars: number
  readonly hash: string
  readonly ref: ItemRef
}

interface CapturedRequest {
  readonly model: Model.Ref
  readonly compactionID: SessionMessage.ID | undefined
  readonly system: ReadonlyArray<CapturedSlice>
  readonly systemChars: number
  readonly systemTokens: number
  readonly tools: ReadonlyArray<{ readonly label: string; readonly source: string; readonly chars: number; readonly hash: string }>
  readonly toolChars: number
  readonly toolsJsonHash: string
  readonly extraMessageCount: number
  readonly extraMessageTokens: number
}

interface DetailedSlice {
  readonly wire: string
  readonly label: string
  readonly source: string
  readonly category: BucketID
  readonly chars: number
  readonly tokens: number
  readonly meta?: string
  readonly ref: ItemRef
  readonly text?: string
}

export interface DetailedPrompt {
  readonly available: boolean
  readonly source: PromptSource
  readonly systemChars: number
  readonly systemTokens: number
  readonly toolChars: number
  readonly toolTokens: number
  readonly toolCount: number
  readonly extraMessageCount?: number
  readonly extraMessageTokens?: number
  readonly system: ReadonlyArray<DetailedSlice>
  readonly tools: ReadonlyArray<PromptPart>
  readonly toolsJson?: string
  readonly rawValues: Readonly<Record<string, Schema.Json>>
}

const blobStore = new Map<string, string>()
const sessionStore = new Map<string, CapturedRequest>()

function lruSet<K, V>(map: Map<K, V>, key: K, value: V, limit: number) {
  if (map.has(key)) map.delete(key)
  else if (map.size >= limit) {
    const oldest = map.keys().next().value
    if (oldest !== undefined) map.delete(oldest)
  }
  map.set(key, value)
}

function intern(text: string): string {
  const hash = createHash("sha256").update(text).digest("hex")
  lruSet(blobStore, hash, text, MAX_BLOBS)
  return hash
}

const serializeTool = (tool: ToolEntry | { name: string; description: string; inputSchema: unknown; outputSchema?: unknown }) =>
  "type" in tool && tool.type === "namespace"
    ? JSON.stringify({ name: tool.name, description: tool.description, tools: tool.tools })
    : JSON.stringify({ name: tool.name, description: tool.description, inputSchema: tool.inputSchema, ...(tool.outputSchema === undefined ? {} : { outputSchema: tool.outputSchema }) })

const pluginLabel = (text: string, idx: number) => {
  const first = text.split(/\r?\n/).find((l) => l.trim().length > 0)?.replace(/^#+\s*/, "").trim() ?? ""
  return first ? snippet(first, 40) : `Plugin system prompt #${idx}`
}

/** Captures the exact post-hook request dispatched to the provider (content-addressed in memory, Option 2b). */
export function recordDispatchedRequest(input: {
  readonly sessionID: SessionSchema.ID
  readonly model: Model.Ref
  readonly agentID: Agent.ID
  readonly agentHasSystem: boolean
  readonly compactionID: SessionMessage.ID | undefined
  readonly preSystem: ReadonlyArray<SystemPart>
  readonly initial: ReadonlyArray<Instructions.Rendered>
  readonly toolNames: string[]
  readonly preMessages: ReadonlyArray<{ readonly id?: string }>
  readonly request: LLMRequest
}) {
  const basePre = input.preSystem[0]?.text ?? ""
  const baseOpt = input.agentHasSystem ? basePre : OptimizePlugin.apply(basePre, input.model.id, input.toolNames)
  const joinedInitial = Instructions.join(input.initial)
  const system: CapturedSlice[] = []
  let systemChars = 0
  let systemTokens = 0
  let pluginIdx = 0

  const add = (wire: string, label: string, source: string, category: BucketID, text: string, ref: ItemRef) => {
    if (text) system.push({ wire, label, source, category, chars: text.length, hash: intern(text), ref })
  }
  const addInitial = (wireIdx: number) => {
    for (const part of input.initial) {
      if (!part.text) continue
      const meta = describeSource(part.key)
      add(`system[${wireIdx}] · ${part.key}`, meta.label, part.key, meta.cat, part.text, meta.ref)
    }
  }

  input.request.system.forEach(({ text }, i) => {
    if (!text) return
    systemChars += text.length
    systemTokens += estimateTokens(text.length)
    if (joinedInitial && text === joinedInitial) return addInitial(i)
    if (joinedInitial && text.includes(joinedInitial)) {
      const at = text.indexOf(joinedInitial)
      const before = text.slice(0, at).trim()
      const after = text.slice(at + joinedInitial.length).trim()
      if (before) add(`system[${i}]`, pluginLabel(before, ++pluginIdx), "plugin/system", "baseline", before, { kind: "system_base", source: "plugin/system" })
      addInitial(i)
      if (after) add(`system[${i}]`, pluginLabel(after, ++pluginIdx), "plugin/system", "baseline", after, { kind: "system_base", source: "plugin/system" })
      return
    }
    if (i === 0) {
      const same = text === basePre
      const opt = !same && text === baseOpt
      const source = same ? (input.agentHasSystem ? `agent/${input.agentID}` : "core/system") : opt ? "core/system-model" : "plugin/system"
      const label = same
        ? input.agentHasSystem ? `Agent prompt: ${input.agentID}` : "Base harness prompt"
        : opt ? `Model system prompt (${input.model.id})` : text.startsWith(baseOpt) || text.startsWith(basePre) ? "System prompt (+plugin)" : "Plugin system prompt"
      return add("system[0]", label, source, "baseline", text, { kind: "system_base", source })
    }
    if (text.startsWith("# Your Model\n")) return add(`system[${i}]`, "Model identity", "plugin/identity", "baseline", text, { kind: "system_base", source: "plugin/identity" })
    add(`system[${i}]`, pluginLabel(text, ++pluginIdx), "plugin/system", "baseline", text, { kind: "system_base", source: "plugin/system" })
  })

  const payloads: string[] = []
  const tools = input.request.tools.map((t) => {
    const payload = serializeTool(t)
    payloads.push(payload)
    return { label: t.name, source: `tool/${t.name}`, chars: payload.length, hash: intern(payload) }
  })
  const extraMessageCount = input.request.messages.length - input.preMessages.length
  let extraMessageTokens = 0
  if (extraMessageCount > 0) {
    const preIDs = new Set(input.preMessages.flatMap((m) => (m.id ? [m.id] : [])))
    for (const msg of input.request.messages.filter((m) => !m.id || !preIDs.has(m.id)).slice(-extraMessageCount)) {
      for (const part of msg.content) extraMessageTokens += SessionCompaction.estimatePart(part)
    }
  }
  lruSet(
    sessionStore,
    input.sessionID,
    { model: input.model, compactionID: input.compactionID, system, systemChars, systemTokens, tools, toolChars: tools.reduce((s, t) => s + t.chars, 0), toolsJsonHash: payloads.length ? intern(`[${payloads.join(",")}]`) : "", extraMessageCount, extraMessageTokens },
    MAX_SESSIONS,
  )
}

function expandInstructionFile(
  wire: string,
  key: string,
  value: Schema.Json | undefined,
  includeText: boolean,
  paths: GlobalPaths,
): DetailedSlice[] {
  if (value === undefined || (key !== "core/instructions" && key !== "core/cwd-instructions")) return []
  const files = key === "core/cwd-instructions" ? Option.getOrUndefined(Option.map(decodeCwd(value), (v) => (Array.isArray(v) ? v : [v]))) : Option.getOrUndefined(decodeDiscovery(value))
  if (!files?.length) return []
  return files.map((file, index) => {
    const text = InstructionDiscovery.render([file])
    const global = isGlobalAgentsPath(file.path, paths)
    return { wire, label: shortPath(file.path) || "AGENTS.md", source: key, category: global ? "agents_global" : "agents_local", chars: text.length, tokens: estimateTokens(text.length), meta: global ? "global" : "dir-scoped", ref: { kind: "instruction_agent", source: key, index, name: file.path }, ...(includeText ? { text } : {}) }
  })
}

export const toPromptSummary = (d: DetailedPrompt): Prompt => ({
  available: d.available,
  source: d.source,
  systemChars: d.systemChars,
  systemTokens: d.systemTokens,
  toolChars: d.toolChars,
  toolTokens: d.toolTokens,
  toolCount: d.toolCount,
  ...(d.extraMessageCount ? { extraMessageCount: d.extraMessageCount } : {}),
  ...(d.extraMessageTokens ? { extraMessageTokens: d.extraMessageTokens } : {}),
  system: d.system.map(({ label, source, chars, tokens, text }) => ({ label, source, chars, tokens, ...(text === undefined ? {} : { text }) })),
  tools: d.tools,
})

const sourceRank = (key: string) => {
  if (key === "core/agent") return SessionContext.INSTRUCTION_SOURCE_ORDER.length + 1
  const idx = SessionContext.INSTRUCTION_SOURCE_ORDER.indexOf(key)
  return idx >= 0 ? idx : SessionContext.INSTRUCTION_SOURCE_ORDER.length
}

/** Resolves prompt parts via precedence: `captured` (post-hook) -> `live` -> `estimated` (cold SQLite). */
export const resolvePrompt = Effect.fnUntraced(function* (input: {
  readonly sessionID: SessionSchema.ID
  readonly model: Model.Ref | undefined
  readonly compactionID: SessionMessage.ID | undefined
  readonly targetLocation: { readonly directory: string; readonly workspaceID: string | undefined }
  readonly rawValues: Readonly<Record<string, Schema.Json>>
  readonly includeText: boolean
  readonly paths: GlobalPaths
}): Effect.fn.Return<DetailedPrompt> {
  const { sessionID, model, compactionID, targetLocation, rawValues, includeText, paths } = input

  const cap = sessionStore.get(sessionID)
  if (
    cap &&
    cap.compactionID === compactionID &&
    (!model || (cap.model.providerID === model.providerID && cap.model.id === model.id)) &&
    (!includeText || (cap.system.every((s) => blobStore.has(s.hash)) && cap.tools.every((t) => blobStore.has(t.hash)) && (!cap.toolsJsonHash || blobStore.has(cap.toolsJsonHash))))
  ) {
    const system = cap.system.flatMap((s) => {
      const split = expandInstructionFile(s.wire, s.source, rawValues[s.source], includeText, paths)
      return split.length ? split : [{ wire: s.wire, label: s.label, source: s.source, category: s.category, chars: s.chars, tokens: estimateTokens(s.chars), ref: s.ref, ...(includeText ? { text: blobStore.get(s.hash) } : {}) }]
    })
    const tools = cap.tools.map((t) => ({ label: t.label, source: t.source, chars: t.chars, tokens: estimateTokens(t.chars), ...(includeText ? { text: blobStore.get(t.hash) } : {}) }))
    return {
      available: true,
      source: "captured",
      systemChars: cap.systemChars,
      systemTokens: cap.systemTokens,
      toolChars: cap.toolChars,
      toolTokens: estimateTokens(cap.toolChars),
      toolCount: tools.length,
      ...(cap.extraMessageCount ? { extraMessageCount: cap.extraMessageCount } : {}),
      ...(cap.extraMessageTokens ? { extraMessageTokens: cap.extraMessageTokens } : {}),
      system,
      tools,
      ...(includeText && cap.toolsJsonHash ? { toolsJson: blobStore.get(cap.toolsJsonHash) } : {}),
      rawValues,
    }
  }

  const catalog = Option.getOrUndefined(yield* Effect.serviceOption(Model.Service))
  const modelName = (model && catalog ? (yield* catalog.get(model.providerID, model.id))?.name : undefined) ?? model?.id
  const sc = Option.getOrUndefined(yield* Effect.serviceOption(SessionContext.Service))
  const loc = Option.getOrUndefined(yield* Effect.serviceOption(Location.Service))
  const selection =
    sc && loc && loc.directory === targetLocation.directory && loc.workspaceID === targetLocation.workspaceID
      ? yield* sc.select(sessionID).pipe(Effect.orElseSucceed(() => undefined))
      : undefined

  let values = rawValues
  let initial: ReadonlyArray<Instructions.Rendered> = []
  if (selection) {
    if (!Object.keys(values).length) {
      const admission = yield* Instructions.read(selection.instructions).pipe(Effect.flatMap(Instructions.diff), Effect.orElseSucceed(() => undefined))
      if (admission) {
        values = Object.fromEntries(Object.entries(admission.delta).flatMap(([k, h]) => (h !== "removed" && Object.hasOwn(admission.blobs, h) ? [[k, admission.blobs[h]!]] : [])))
      }
    }
    initial = Instructions.renderInitial(selection.instructions, values)
  } else {
    initial = Object.keys(values)
      .toSorted((a, b) => sourceRank(a) - sourceRank(b) || a.localeCompare(b))
      .flatMap((key) => {
        const val = values[key]!
        const text = key.startsWith("api/") ? InstructionEntry.renderBlock(key.slice(4), val) : COLD_RENDERERS[key] ? COLD_RENDERERS[key]!(val) : typeof val === "string" ? val : JSON.stringify(val, null, 2)
        return text ? [{ key: Instructions.Key.make(key), text }] : []
      })
  }

  const toolNames = selection ? selection.tools.definitions.map((t) => t.name) : DEFAULT_COLD_TOOLS
  const rawBase = selection?.agent.info.system ?? SessionSystemPrompt.make(toolNames)
  const baseText = selection?.agent.info.system || !model ? rawBase : OptimizePlugin.apply(rawBase, model.id, toolNames)
  const baseSource = selection?.agent.info.system ? `agent/${selection.agent.id}` : baseText !== rawBase ? "core/system-model" : "core/system"
  const baseLabel = selection?.agent.info.system ? `Agent prompt: ${selection.agent.id}` : baseText !== rawBase && model ? `Model system prompt (${model.id})` : "Base harness prompt"
  const system: DetailedSlice[] = []
  let systemChars = 0
  let systemTokens = 0

  if (baseText) {
    systemChars += baseText.length
    systemTokens += estimateTokens(baseText.length)
    system.push({ wire: "system[0]", label: baseLabel, source: baseSource, category: "baseline", chars: baseText.length, tokens: estimateTokens(baseText.length), ref: { kind: "system_base", source: baseSource }, ...(includeText ? { text: baseText } : {}) })
  }
  if (model && modelName) {
    const idText = IdentityPlugin.identity({ name: modelName, ref: model })
    systemChars += idText.length
    systemTokens += estimateTokens(idText.length)
    system.push({ wire: "system[1]", label: "Model identity", source: "plugin/identity", category: "baseline", chars: idText.length, tokens: estimateTokens(idText.length), ref: { kind: "system_base", source: "plugin/identity" }, ...(includeText ? { text: idText } : {}) })
  }
  const slot = model && modelName ? 2 : 1
  const nonEmpty = initial.filter((p) => p.text.length > 0)
  for (const part of nonEmpty) {
    const wire = `system[${slot}] · ${part.key}`
    const split = expandInstructionFile(wire, part.key, values[part.key], includeText, paths)
    if (split.length) system.push(...split)
    else {
      const meta = describeSource(part.key)
      system.push({ wire, label: meta.label, source: part.key, category: meta.cat, chars: part.text.length, tokens: estimateTokens(part.text.length), ref: meta.ref, ...(includeText ? { text: part.text } : {}) })
    }
  }
  const joinedLen = nonEmpty.length ? nonEmpty.reduce((s, p) => s + p.text.length, 0) + (nonEmpty.length - 1) * 2 : 0
  const payloads: string[] = []
  const tools = (selection?.tools.definitions ?? []).map((t) => {
    const payload = serializeTool(t)
    payloads.push(payload)
    return { label: t.name, source: `tool/${t.name}`, chars: payload.length, tokens: estimateTokens(payload.length), ...(includeText ? { text: payload } : {}) }
  })
  const toolChars = tools.reduce((s, t) => s + t.chars, 0)
  return {
    available: Boolean(selection || nonEmpty.length || baseText),
    source: selection ? "live" : "estimated",
    systemChars: systemChars + joinedLen,
    systemTokens: systemTokens + estimateTokens(joinedLen),
    toolChars,
    toolTokens: estimateTokens(toolChars),
    toolCount: tools.length,
    system,
    tools,
    ...(includeText && payloads.length ? { toolsJson: `[${payloads.join(",")}]` } : {}),
    rawValues: values,
  }
})
