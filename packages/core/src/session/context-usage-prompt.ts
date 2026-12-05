import type { BucketID, ItemRef, Prompt, PromptPart, PromptSource } from "@opencode/schema/session-context-usage"
import { isRecord } from "@opencode/util/record"
import { Effect, Option, Schema } from "effect"
import { CodeModeInstructions } from "../codemode/instructions.js"
import type { Database } from "../database/database.js"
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
import { type CapturedModelRef, type CapturedRequest, getCapturedRequest } from "./context-request-capture.js"
import { SessionContext } from "./context.js"
import {
  type GlobalPaths,
  describeSource,
  estimateTokens,
  isGlobalAgentsPath,
  promptCharsPerToken,
  shortPath,
  snippet,
} from "./context-usage-classify.js"
import { SessionCwdInstructions } from "./cwd-instructions.js"
import { InstructionEntry } from "./instruction-entry.js"
import type { SessionSchema } from "./schema.js"
import { SessionSystemPrompt } from "./system-prompt.js"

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
  "core/agent": (v) =>
    Option.getOrUndefined(Option.map(decodeAgent(v), AgentInstructions.render)) ??
    (typeof v === "string" ? v : undefined),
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
  readonly capturedThroughSeq?: number
  readonly systemChars: number
  readonly systemTokens: number
  readonly toolChars: number
  readonly toolTokens: number
  readonly toolCount: number
  readonly extraMessageCount?: number
  readonly extraMessageTokens?: number
  readonly system: ReadonlyArray<DetailedSlice>
  readonly tools: ReadonlyArray<PromptPart>
  readonly rawValues: Readonly<Record<string, Schema.Json>>
}

function safeJsonStringify(value: unknown): string {
  try {
    return JSON.stringify(value) ?? ""
  } catch {
    const ancestors: object[] = []
    try {
      return (
        JSON.stringify(value, function (_key, v: unknown) {
          if (typeof v === "bigint") return v.toString()
          if (typeof v === "object" && v !== null) {
            while (ancestors.length > 0 && ancestors.at(-1) !== this) ancestors.pop()
            if (ancestors.includes(v)) return "[Circular]"
            ancestors.push(v)
          }
          return v
        }) ?? ""
      )
    } catch {
      return ""
    }
  }
}

const serializeTools = (tools: ReadonlyArray<unknown>, includeText: boolean): ReadonlyArray<PromptPart> =>
  tools.map((tool) => {
    const name = isRecord(tool) && typeof tool.name === "string" ? tool.name : "tool"
    const payload = safeJsonStringify(tool)
    return {
      label: name,
      source: `tool/${name}`,
      chars: payload.length,
      tokens: estimateTokens(payload.length, 3.5),
      ...(includeText ? { text: payload } : {}),
    }
  })

const pluginLabel = (text: string, idx: number) => {
  const first =
    text
      .split(/\r?\n/)
      .find((l) => l.trim().length > 0)
      ?.replace(/^#+\s*/, "")
      .trim() ?? ""
  return first ? snippet(first, 40) : `Plugin system prompt #${idx}`
}

const sameModel = (a: CapturedModelRef | null | undefined, b: CapturedModelRef | null | undefined) =>
  a !== null && a !== undefined && b !== null && b !== undefined && a.providerID === b.providerID && a.id === b.id

function matchesCapture(
  cap: CapturedRequest,
  input: {
    readonly sessionCreatedAt: number
    readonly agentID: string | undefined
    readonly model: Model.Ref | undefined
    readonly sessionModel: Model.Ref | undefined
    readonly compactionSeq: number
    readonly instEpochStart: number | null
    readonly instThroughSeq: number | null
  },
): boolean {
  if (cap.sessionCreatedAt !== input.sessionCreatedAt) return false
  if (input.agentID !== undefined ? cap.agentID !== input.agentID : cap.sessionAgent !== null) return false
  if (input.model && !sameModel(cap.model, input.model)) return false
  if (input.sessionModel) {
    if (!sameModel(cap.model, input.sessionModel) && !sameModel(cap.sessionModel, input.sessionModel)) return false
  } else if (cap.sessionModel !== null) {
    return false
  }
  if (cap.compactionSeq !== input.compactionSeq) return false
  if (cap.instEpochStart !== null && cap.instEpochStart !== input.instEpochStart) return false
  if (cap.instThroughSeq !== null && cap.instThroughSeq !== input.instThroughSeq) return false
  return true
}

function expandInstructionFile(
  wire: string,
  key: string,
  value: Schema.Json | undefined,
  includeText: boolean,
  paths: GlobalPaths,
): DetailedSlice[] {
  if (value === undefined || (key !== "core/instructions" && key !== "core/cwd-instructions")) return []
  const files =
    key === "core/cwd-instructions"
      ? Option.getOrUndefined(Option.map(decodeCwd(value), (v) => (Array.isArray(v) ? v : [v])))
      : Option.getOrUndefined(decodeDiscovery(value))
  if (!files?.length) return []
  const cpt = promptCharsPerToken(key)
  return files.map((file, index) => {
    const text = InstructionDiscovery.render([file])
    const global = isGlobalAgentsPath(file.path, paths)
    return {
      wire,
      label: shortPath(file.path) || "AGENTS.md",
      source: key,
      category: global ? "agents_global" : "agents_local",
      chars: text.length,
      tokens: estimateTokens(text.length, cpt),
      meta: global ? "global" : "dir-scoped",
      ref: { kind: "instruction_agent", source: key, index, name: file.path },
      ...(includeText ? { text } : {}),
    }
  })
}

function materializeCaptured(
  cap: CapturedRequest,
  rawValues: Readonly<Record<string, Schema.Json>>,
  includeText: boolean,
  paths: GlobalPaths,
): DetailedPrompt {
  const basePre = cap.preSystemTexts[0] ?? ""
  const baseOpt = cap.agentHasSystem ? basePre : OptimizePlugin.apply(basePre, cap.model.id, cap.toolNames)
  const joinedInitial = cap.preInitialSlices
    .filter((p) => p.text.length > 0)
    .map((p) => p.text)
    .join("\n\n")
  const system: DetailedSlice[] = []
  let systemChars = 0
  let pluginIdx = 0

  const add = (wire: string, label: string, source: string, category: BucketID, text: string, ref: ItemRef) => {
    if (!text) return
    system.push({
      wire,
      label,
      source,
      category,
      chars: text.length,
      tokens: estimateTokens(text.length, promptCharsPerToken(source)),
      ref,
      ...(includeText ? { text } : {}),
    })
  }
  const addInitial = (wireIdx: number) => {
    for (const part of cap.preInitialSlices) {
      if (!part.text) continue
      const wire = `system[${wireIdx}] · ${part.key}`
      const split = expandInstructionFile(wire, part.key, rawValues[part.key], includeText, paths)
      if (split.length) {
        system.push(...split)
      } else {
        const meta = describeSource(part.key)
        add(wire, meta.label, part.key, meta.cat, part.text, meta.ref)
      }
    }
  }

  cap.postSystemTexts.forEach((text, i) => {
    if (!text) return
    systemChars += text.length
    if (joinedInitial && text === joinedInitial) return addInitial(i)
    if (joinedInitial && text.includes(joinedInitial)) {
      const at = text.indexOf(joinedInitial)
      const before = text.slice(0, at).trim()
      const after = text.slice(at + joinedInitial.length).trim()
      if (before) {
        add(`system[${i}]`, pluginLabel(before, ++pluginIdx), "plugin/system", "baseline", before, {
          kind: "system_base",
          source: "plugin/system",
        })
      }
      addInitial(i)
      if (after) {
        add(`system[${i}]`, pluginLabel(after, ++pluginIdx), "plugin/system", "baseline", after, {
          kind: "system_base",
          source: "plugin/system",
        })
      }
      return
    }
    if (i === 0) {
      const same = text === basePre
      const opt = !same && text === baseOpt
      const source = same
        ? cap.agentHasSystem
          ? `agent/${cap.agentID}`
          : "core/system"
        : opt
          ? "core/system-model"
          : "plugin/system"
      const label = same
        ? cap.agentHasSystem
          ? `Agent prompt: ${cap.agentID}`
          : "Base harness prompt"
        : opt
          ? `Model system prompt (${cap.model.id})`
          : text.startsWith(baseOpt) || text.startsWith(basePre)
            ? "System prompt (+plugin)"
            : "Plugin system prompt"
      return add("system[0]", label, source, "baseline", text, { kind: "system_base", source })
    }
    if (text.startsWith("# Your Model\n")) {
      return add(`system[${i}]`, "Model identity", "plugin/identity", "baseline", text, {
        kind: "system_base",
        source: "plugin/identity",
      })
    }
    add(`system[${i}]`, pluginLabel(text, ++pluginIdx), "plugin/system", "baseline", text, {
      kind: "system_base",
      source: "plugin/system",
    })
  })

  const tools = serializeTools(cap.tools, includeText)
  const toolChars = tools.reduce((s, t) => s + t.chars, 0)
  const systemTokens = system.reduce((s, part) => s + part.tokens, 0)
  const extraMessageCount = Math.max(0, cap.injectedMessageCount)
  const extraMessageTokens = Math.max(0, cap.injectedMessageTokens)
  return {
    available: true,
    source: "captured",
    capturedThroughSeq: Math.max(0, cap.throughSeq),
    systemChars,
    systemTokens,
    toolChars,
    toolTokens: estimateTokens(toolChars, 3.5),
    toolCount: tools.length,
    ...(extraMessageCount > 0 ? { extraMessageCount } : {}),
    ...(extraMessageTokens > 0 ? { extraMessageTokens } : {}),
    system,
    tools,
    rawValues,
  }
}

export const toPromptSummary = (d: DetailedPrompt): Prompt => ({
  available: d.available,
  source: d.source,
  ...(d.capturedThroughSeq === undefined ? {} : { capturedThroughSeq: d.capturedThroughSeq }),
  systemChars: d.systemChars,
  systemTokens: d.systemTokens,
  toolChars: d.toolChars,
  toolTokens: d.toolTokens,
  toolCount: d.toolCount,
  ...(d.extraMessageCount ? { extraMessageCount: d.extraMessageCount } : {}),
  ...(d.extraMessageTokens ? { extraMessageTokens: d.extraMessageTokens } : {}),
  system: d.system.map(({ label, source, chars, tokens, text }) => ({
    label,
    source,
    chars,
    tokens,
    ...(text === undefined ? {} : { text }),
  })),
  tools: d.tools,
})

const sourceRank = (key: string) => {
  if (key === "core/agent") return SessionContext.INSTRUCTION_SOURCE_ORDER.length + 1
  const idx = SessionContext.INSTRUCTION_SOURCE_ORDER.indexOf(key)
  return idx >= 0 ? idx : SessionContext.INSTRUCTION_SOURCE_ORDER.length
}

/** Resolves prompt parts via precedence: `captured` (post-hook) -> `live` -> `estimated` (cold SQLite). */
export const resolvePrompt = Effect.fnUntraced(function* (input: {
  readonly db: Database.Interface["db"]
  readonly sessionID: SessionSchema.ID
  readonly sessionCreatedAt: number
  readonly agentID: string | undefined
  readonly model: Model.Ref | undefined
  readonly sessionModel: Model.Ref | undefined
  readonly compactionSeq: number
  readonly instEpochStart: number | null
  readonly instThroughSeq: number | null
  readonly targetLocation: { readonly directory: string; readonly workspaceID: string | undefined }
  readonly rawValues: Readonly<Record<string, Schema.Json>>
  readonly includeText: boolean
  readonly paths: GlobalPaths
}): Effect.fn.Return<DetailedPrompt> {
  const { db, sessionID, model, targetLocation, rawValues, includeText, paths } = input

  const cap = getCapturedRequest(db, sessionID)
  if (cap && matchesCapture(cap, input)) {
    return materializeCaptured(cap, rawValues, includeText, paths)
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
      const admission = yield* Instructions.read(selection.instructions).pipe(
        Effect.flatMap(Instructions.diff),
        Effect.orElseSucceed(() => undefined),
      )
      if (admission) {
        values = Object.fromEntries(
          Object.entries(admission.delta).flatMap(([k, h]) =>
            h !== "removed" && Object.hasOwn(admission.blobs, h) ? [[k, admission.blobs[h]!]] : [],
          ),
        )
      }
    }
    initial = Instructions.renderInitial(selection.instructions, values)
  } else {
    initial = Object.keys(values)
      .toSorted((a, b) => sourceRank(a) - sourceRank(b) || a.localeCompare(b))
      .flatMap((key) => {
        const val = values[key]!
        const text = key.startsWith("api/")
          ? InstructionEntry.renderBlock(key.slice(4), val)
          : COLD_RENDERERS[key]
            ? COLD_RENDERERS[key]!(val)
            : typeof val === "string"
              ? val
              : JSON.stringify(val, null, 2)
        return text ? [{ key: Instructions.Key.make(key), text }] : []
      })
  }

  // On cold estimated sessions, do not guess legacy direct tools (shell/write/edit); only pass
  // ["execute"] when the persisted instruction baseline shows Code Mode was active.
  const toolNames = selection
    ? selection.tools.definitions.map((t) => t.name)
    : Object.hasOwn(values, "core/codemode")
      ? ["execute"]
      : []
  const rawBase = selection?.agent.info.system ?? SessionSystemPrompt.make(toolNames)
  const baseText = selection?.agent.info.system || !model ? rawBase : OptimizePlugin.apply(rawBase, model.id, toolNames)
  const baseSource = selection?.agent.info.system
    ? `agent/${selection.agent.id}`
    : baseText !== rawBase
      ? "core/system-model"
      : "core/system"
  const baseLabel = selection?.agent.info.system
    ? `Agent prompt: ${selection.agent.id}`
    : baseText !== rawBase && model
      ? `Model system prompt (${model.id})`
      : "Base harness prompt"
  const system: DetailedSlice[] = []
  let systemChars = 0

  if (baseText) {
    systemChars += baseText.length
    system.push({
      wire: "system[0]",
      label: baseLabel,
      source: baseSource,
      category: "baseline",
      chars: baseText.length,
      tokens: estimateTokens(baseText.length, promptCharsPerToken(baseSource)),
      ref: { kind: "system_base", source: baseSource },
      ...(includeText ? { text: baseText } : {}),
    })
  }
  if (model && modelName) {
    const idText = IdentityPlugin.identity({ name: modelName, ref: model })
    systemChars += idText.length
    system.push({
      wire: "system[1]",
      label: "Model identity",
      source: "plugin/identity",
      category: "baseline",
      chars: idText.length,
      tokens: estimateTokens(idText.length, promptCharsPerToken("plugin/identity")),
      ref: { kind: "system_base", source: "plugin/identity" },
      ...(includeText ? { text: idText } : {}),
    })
  }
  const slot = model && modelName ? 2 : 1
  const nonEmpty = initial.filter((p) => p.text.length > 0)
  for (const part of nonEmpty) {
    const wire = `system[${slot}] · ${part.key}`
    const split = expandInstructionFile(wire, part.key, values[part.key], includeText, paths)
    if (split.length) {
      system.push(...split)
    } else {
      const meta = describeSource(part.key)
      system.push({
        wire,
        label: meta.label,
        source: part.key,
        category: meta.cat,
        chars: part.text.length,
        tokens: estimateTokens(part.text.length, promptCharsPerToken(part.key)),
        ref: meta.ref,
        ...(includeText ? { text: part.text } : {}),
      })
    }
  }
  const joinedLen = nonEmpty.length ? nonEmpty.reduce((s, p) => s + p.text.length, 0) + (nonEmpty.length - 1) * 2 : 0
  const systemTokens = system.reduce((s, part) => s + part.tokens, 0)
  const tools = serializeTools(selection?.tools.definitions ?? [], includeText)
  const toolChars = tools.reduce((s, t) => s + t.chars, 0)
  return {
    available: Boolean(selection || nonEmpty.length || baseText),
    source: selection ? "live" : "estimated",
    systemChars: systemChars + joinedLen,
    systemTokens,
    toolChars,
    toolTokens: estimateTokens(toolChars, 3.5),
    toolCount: tools.length,
    system,
    tools,
    rawValues: values,
  }
})
