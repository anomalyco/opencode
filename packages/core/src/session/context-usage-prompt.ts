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
import { SessionContext } from "./context.js"
import {
  type GlobalPaths,
  describeSource,
  estimateTokens,
  isGlobalAgentsPath,
  promptCharsPerToken,
  shortPath,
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

type DatabaseService = Database.Interface["db"]

const MAX_PROMPT_CACHE_SESSIONS = 32
const PROMPT_CACHE_TTL_MS = 30_000
const promptCache = new WeakMap<
  DatabaseService,
  Map<string, { readonly key: string; readonly expiresAt: number; readonly prompt: DetailedPrompt }>
>()

export const COLD_RENDERERS: Readonly<
  Record<SessionContext.InstructionSourceKey, (v: Schema.Json) => string | undefined>
> = {
  "core/codemode": decodeWith(CodeModeInstructions.codec, CodeModeInstructions.render),
  "core/codemode-agents": (v) => (typeof v === "string" ? v : undefined),
  "core/mcp-guidance": decodeWith(McpInstructions.codec, McpInstructions.render),
  "core/reference-guidance": decodeWith(ReferenceInstructions.codec, ReferenceInstructions.render),
  "core/skill-guidance": decodeWith(SkillInstructions.codec, SkillInstructions.render),
  "core/machines/v2": decodeWith(MachineInstructions.codec, MachineInstructions.render),
  "core/instructions": decodeWith(InstructionDiscovery.codec, InstructionDiscovery.render),
  "core/date": (v) => (typeof v === "string" ? InstructionBuiltIns.renderDate(v) : undefined),
  "core/environment": (v) => (typeof v === "string" ? InstructionBuiltIns.renderEnvironment(v) : undefined),
  "core/cwd-instructions": decodeWith(SessionCwdInstructions.codec, SessionCwdInstructions.render),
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
  readonly systemChars: number
  readonly systemTokens: number
  readonly toolChars: number
  readonly toolTokens: number
  readonly toolCount: number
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

export const toPromptSummary = (d: DetailedPrompt): Prompt => ({
  available: d.available,
  source: d.source,
  systemChars: d.systemChars,
  systemTokens: d.systemTokens,
  toolChars: d.toolChars,
  toolTokens: d.toolTokens,
  toolCount: d.toolCount,
  system: d.system.map(({ label, source, chars, tokens, text }) => ({
    label,
    source,
    chars,
    tokens,
    ...(text === undefined ? {} : { text }),
  })),
  tools: d.tools,
})

const stripPromptText = (prompt: DetailedPrompt): DetailedPrompt => ({
  ...prompt,
  system: prompt.system.map(({ text: _text, ...rest }) => rest),
  tools: prompt.tools.map(({ text: _text, ...rest }) => rest),
})

const renderColdValue = (key: string, val: Schema.Json): string | undefined => {
  if (key.startsWith("api/")) return InstructionEntry.renderBlock(key.slice(4), val)
  if (Object.hasOwn(COLD_RENDERERS, key)) return COLD_RENDERERS[key as SessionContext.InstructionSourceKey](val)
  return typeof val === "string" ? val : JSON.stringify(val, null, 2)
}

/**
 * Reconstructs system prompt slices and direct tool definitions at query time (`live` -> `estimated`).
 *
 * Context inspection is intentionally query-time `GET`-only: no live `runner/llm.ts` hook and no
 * in-memory request retention, keeping responses consistent across restarts and processes. This
 * includes built-in per-model prompts (`OptimizePlugin`), model identity (`IdentityPlugin`),
 * `agent.info.system`, persisted `instruction_state` (including `PlanPlugin` via `core/agent`),
 * and (when mounted) `tools.definitions[]`. Dynamic mutations made inside `session.hook("context")`
 * (e.g. `GoalPlugin` and third-party plugins), as well as `tools.definitions[]` when the session's
 * location is cold/unmounted, are not reconstructed verbatim — their token footprint reconciles
 * honestly into `unattributed` and can be added later as an isolated capture follow-up if needed.
 *
 * Live `SessionContext.select()` results are cached per `db` (bounded LRU, 30s TTL) with full text
 * so switching between `usage` (`includeText=false`) and `raw?includePrompt=true` reuses the entry.
 */
export const resolvePrompt = Effect.fnUntraced(function* (input: {
  readonly db?: DatabaseService | undefined
  readonly sessionID: SessionSchema.ID
  readonly agent?: string | undefined
  readonly model: Model.Ref | undefined
  readonly sessionModel?: Model.Ref | undefined
  readonly instEpoch?: number | null | undefined
  readonly instThrough?: number | null | undefined
  readonly targetLocation: { readonly directory: string; readonly workspaceID: string | undefined }
  readonly rawValues: Readonly<Record<string, Schema.Json>>
  readonly includeText: boolean
  readonly paths: GlobalPaths
}): Effect.fn.Return<DetailedPrompt> {
  const {
    db,
    sessionID,
    agent,
    model,
    sessionModel,
    instEpoch,
    instThrough,
    targetLocation,
    rawValues,
    includeText,
    paths,
  } = input

  const sc = Option.getOrUndefined(yield* Effect.serviceOption(SessionContext.Service))
  const loc = Option.getOrUndefined(yield* Effect.serviceOption(Location.Service))
  const mounted = Boolean(
    sc && loc && loc.directory === targetLocation.directory && loc.workspaceID === targetLocation.workspaceID,
  )
  const cacheKey =
    db && mounted
      ? [
          targetLocation.directory,
          targetLocation.workspaceID ?? "",
          agent ?? "",
          model?.providerID ?? "",
          model?.id ?? "",
          model?.variant ?? "",
          sessionModel?.providerID ?? "",
          sessionModel?.id ?? "",
          sessionModel?.variant ?? "",
          instEpoch ?? -1,
          instThrough ?? -1,
          paths.home,
          paths.config,
        ].join("\0")
      : undefined
  if (db && cacheKey !== undefined) {
    const lru = promptCache.get(db)
    const hit = lru?.get(sessionID)
    if (hit) {
      const now = Date.now()
      if (hit.key === cacheKey && hit.expiresAt > now) {
        lru!.delete(sessionID)
        lru!.set(sessionID, hit)
        return includeText ? hit.prompt : stripPromptText(hit.prompt)
      }
      if (hit.expiresAt <= now) lru!.delete(sessionID)
    }
  }

  const catalog = Option.getOrUndefined(yield* Effect.serviceOption(Model.Service))
  const modelName = (model && catalog ? (yield* catalog.get(model.providerID, model.id))?.name : undefined) ?? model?.id
  const selection = mounted ? yield* sc!.select(sessionID).pipe(Effect.orElseSucceed(() => undefined)) : undefined
  const captureText = includeText || Boolean(db && cacheKey !== undefined && selection)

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
      .toSorted(
        (a, b) =>
          SessionContext.instructionSourceRank(a) - SessionContext.instructionSourceRank(b) || a.localeCompare(b),
      )
      .flatMap((key) => {
        const text = renderColdValue(key, values[key]!)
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
      ...(captureText ? { text: baseText } : {}),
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
      ...(captureText ? { text: idText } : {}),
    })
  }
  const slot = model && modelName ? 2 : 1
  const nonEmpty = initial.filter((p) => p.text.length > 0)
  for (const part of nonEmpty) {
    const wire = `system[${slot}] · ${part.key}`
    const split = expandInstructionFile(wire, part.key, values[part.key], captureText, paths)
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
        ...(captureText ? { text: part.text } : {}),
      })
    }
  }
  const joinedLen = nonEmpty.length ? nonEmpty.reduce((s, p) => s + p.text.length, 0) + (nonEmpty.length - 1) * 2 : 0
  const systemTokens = system.reduce((s, part) => s + part.tokens, 0)
  const tools = serializeTools(selection?.tools.definitions ?? [], captureText)
  const toolChars = tools.reduce((s, t) => s + t.chars, 0)
  const prompt: DetailedPrompt = {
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
  if (db && cacheKey !== undefined && selection) {
    let lru = promptCache.get(db)
    if (!lru) promptCache.set(db, (lru = new Map()))
    if (lru.has(sessionID)) {
      lru.delete(sessionID)
    } else if (lru.size >= MAX_PROMPT_CACHE_SESSIONS) {
      const oldest = lru.keys().next().value
      if (oldest !== undefined) lru.delete(oldest)
    }
    lru.set(sessionID, { key: cacheKey, expiresAt: Date.now() + PROMPT_CACHE_TTL_MS, prompt })
  }
  return includeText || !captureText ? prompt : stripPromptText(prompt)
})
