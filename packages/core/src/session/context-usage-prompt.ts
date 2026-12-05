import { eq, inArray } from "drizzle-orm"
import { Effect, Option, Schema } from "effect"
import type { BucketID, ItemRef, Prompt, PromptPart, PromptSource } from "@opencode/schema/session-context-usage"
import { isRecord } from "@opencode/util/record"
import { CodeModeCatalog } from "../codemode/catalog.js"
import { CodeModeInstructions } from "../codemode/instructions.js"
import type { Database } from "../database/database.js"
import { Instructions } from "../instructions/index.js"
import { Location } from "../location.js"
import { McpTool } from "../tool/mcp.js"
import { SessionContext } from "./context.js"
import type { SessionSchema } from "./schema.js"
import { InstructionBlobTable, InstructionStateTable } from "./sql.js"
import { SessionSystemPrompt } from "./system-prompt.js"

type DatabaseService = Database.Interface["db"]

const BLOB_BATCH_SIZE = 500
const decodeCodeModeSummary = Schema.decodeUnknownOption(CodeModeCatalog.Summary)

export const INSTRUCTION_SOURCE_ORDER: ReadonlyArray<string> = [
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

export type DetailedSystemSlice = {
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

export type DetailedPrompt = {
  readonly available: boolean
  readonly source: PromptSource
  readonly systemChars: number
  readonly systemTokens: number
  readonly toolChars: number
  readonly toolTokens: number
  readonly toolCount: number
  readonly system: ReadonlyArray<DetailedSystemSlice>
  readonly tools: ReadonlyArray<PromptPart>
  readonly toolsJson?: string
}

export function instructionSourceRank(source: string) {
  if (source === "core/agent") return INSTRUCTION_SOURCE_ORDER.length + 1
  const idx = INSTRUCTION_SOURCE_ORDER.indexOf(source)
  return idx >= 0 ? idx : INSTRUCTION_SOURCE_ORDER.length
}

export function compareInstructionKeys(a: string, b: string) {
  const diff = instructionSourceRank(a) - instructionSourceRank(b)
  return diff !== 0 ? diff : a.localeCompare(b)
}

export function isGlobalAgentsPath(rawPath: string, home: string) {
  const normalized = rawPath.replace(/\\/g, "/").toLowerCase()
  if (normalized.includes("/temp/") || normalized.includes("/worktrees/")) return false
  if (
    normalized.includes("/.config/opencode/") ||
    normalized.includes("/.claude/") ||
    normalized.includes("/.opencode/agents") ||
    normalized.includes("/appdata/roaming/opencode/") ||
    normalized.includes("/appdata/roaming/rune-opencode/")
  ) {
    return true
  }
  const normalizedHome = home.replace(/\\/g, "/").toLowerCase()
  return normalizedHome.length > 0 && normalized.startsWith(`${normalizedHome}/.`)
}

export function shortPath(raw: string) {
  if (!raw) return ""
  const parts = raw.replace(/\\/g, "/").split("/").filter(Boolean)
  return parts.length >= 2 ? parts.slice(-2).join("/") : raw
}

export function estimatePromptTokens(chars: number) {
  return chars > 0 ? Math.round(chars / 3.5) : 0
}

export function labelForInstructionSource(key: string) {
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

export function categoryForInstructionSource(key: string): BucketID {
  if (key === "core/codemode" || key === "core/codemode-agents") return "cm_catalog"
  if (key === "core/mcp-guidance") return "mcp"
  if (key === "core/skill-guidance") return "skills"
  if (key === "core/instructions" || key === "core/cwd-instructions") return "agents_local"
  return "baseline"
}

function refForInstructionSource(key: string): ItemRef {
  if (key === "core/codemode" || key === "core/codemode-agents") {
    return { kind: "instruction_codemode", source: key }
  }
  if (key === "core/mcp-guidance") return { kind: "instruction_mcp", source: key }
  if (key === "core/skill-guidance") return { kind: "instruction_skill", source: key }
  if (key === "core/reference-guidance") return { kind: "instruction_reference", source: key }
  if (key === "core/instructions" || key === "core/cwd-instructions") {
    return { kind: "instruction_agent", source: key }
  }
  if (key.startsWith("api/")) return { kind: "instruction", source: key, name: key.slice(4) }
  return { kind: "instruction", source: key }
}

export const loadInstructionBlobs = Effect.fnUntraced(function* (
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

export function toPromptSummary(detailed: DetailedPrompt): Prompt {
  return {
    available: detailed.available,
    source: detailed.source,
    systemChars: detailed.systemChars,
    systemTokens: detailed.systemTokens,
    toolChars: detailed.toolChars,
    toolTokens: detailed.toolTokens,
    toolCount: detailed.toolCount,
    system: detailed.system.map((part) => ({
      label: part.label,
      source: part.source,
      chars: part.chars,
      tokens: part.tokens,
      ...(part.text === undefined ? {} : { text: part.text }),
    })),
    tools: detailed.tools,
  }
}

export const resolveDetailedPrompt = Effect.fnUntraced(function* (
  db: DatabaseService,
  sessionID: SessionSchema.ID,
  targetLocation: { readonly directory: string; readonly workspaceID: string | undefined },
  includeText: boolean,
  home: string,
  preloaded?: {
    readonly initialValues: Readonly<Record<string, string>> | undefined
    readonly blobs: ReadonlyMap<string, Schema.Json | null>
  },
): Effect.fn.Return<DetailedPrompt> {
  const sessionContext = Option.getOrUndefined(yield* Effect.serviceOption(SessionContext.Service))
  const location = Option.getOrUndefined(yield* Effect.serviceOption(Location.Service))
  const canUseLive =
    sessionContext !== undefined &&
    location !== undefined &&
    location.directory === targetLocation.directory &&
    location.workspaceID === targetLocation.workspaceID

  // Mirrors SessionModelRequest.baseTranscript without triggering session.context plugin hooks (which have side effects).
  const selection = canUseLive
    ? yield* sessionContext.select(sessionID).pipe(Effect.orElseSucceed(() => undefined))
    : undefined

  let storedValues: Readonly<Record<string, string>> | undefined
  let blobs: ReadonlyMap<string, Schema.Json | null>
  if (preloaded) {
    storedValues = preloaded.initialValues
    blobs = preloaded.blobs
  } else {
    const row = yield* db
      .select({ initialValues: InstructionStateTable.initial_values })
      .from(InstructionStateTable)
      .where(eq(InstructionStateTable.session_id, sessionID))
      .get()
      .pipe(Effect.orDie)
    const rowValues = row?.initialValues
    storedValues = rowValues
    blobs = rowValues
      ? yield* loadInstructionBlobs(db, Object.values(rowValues))
      : new Map<string, Schema.Json | null>()
  }

  if (!selection) {
    return buildColdPrompt(storedValues, blobs, includeText, home)
  }

  let rawValues: Record<string, Schema.Json> = {}
  let initial: ReadonlyArray<Instructions.Rendered> = []
  if (storedValues) {
    for (const [key, hash] of Object.entries(storedValues)) {
      const blob = blobs.get(hash)
      if (blob !== undefined) rawValues[key] = blob
    }
    initial = Instructions.renderInitial(selection.instructions, rawValues)
  } else {
    const observed = yield* Instructions.read(selection.instructions)
    const admission = yield* Instructions.diff(observed).pipe(Effect.orElseSucceed(() => undefined))
    if (admission) {
      const values: Record<string, Schema.Json> = {}
      for (const [key, hash] of Object.entries(admission.delta)) {
        if (typeof hash === "string" && Object.hasOwn(admission.blobs, hash)) {
          const blob = admission.blobs[hash]
          if (blob !== undefined) values[key] = blob
        }
      }
      rawValues = values
      initial = Instructions.renderInitial(selection.instructions, values)
    }
  }

  const baseSystemText = selection.agent.info.system
    ? selection.agent.info.system
    : SessionSystemPrompt.make(selection.tools.definitions.map((tool) => tool.name))
  const baseSource = selection.agent.info.system ? `agent/${selection.agent.id}` : "core/system"

  const system: DetailedSystemSlice[] = []
  if (baseSystemText.length > 0) {
    system.push({
      wire: "system[0]",
      label: selection.agent.info.system ? `Agent prompt: ${selection.agent.id}` : "Base harness prompt",
      source: baseSource,
      category: "baseline",
      chars: baseSystemText.length,
      tokens: estimatePromptTokens(baseSystemText.length),
      ref: { kind: "system_base", source: baseSource },
      ...(includeText ? { text: baseSystemText } : {}),
    })
  }

  let sectionCount = 0
  let sectionChars = 0
  for (const part of initial) {
    if (part.text.length === 0) continue
    sectionCount += 1
    sectionChars += part.text.length
    if (part.key === "core/instructions" || part.key === "core/cwd-instructions") {
      const split = buildInstructionFileSlices(part.key, rawValues[part.key], includeText, home)
      if (split.length > 0) {
        system.push(...split)
        continue
      }
    }
    system.push({
      wire: `system[1] · ${part.key}`,
      label: labelForInstructionSource(part.key),
      source: part.key,
      category: categoryForInstructionSource(part.key),
      chars: part.text.length,
      tokens: estimatePromptTokens(part.text.length),
      ref: refForInstructionSource(part.key),
      ...(includeText ? { text: part.text } : {}),
    })
  }

  const joinedInstructionsChars = sectionCount > 0 ? sectionChars + (sectionCount - 1) * 2 : 0
  const systemChars = baseSystemText.length + joinedInstructionsChars
  const systemTokens = estimatePromptTokens(baseSystemText.length) + estimatePromptTokens(joinedInstructionsChars)

  const tools: PromptPart[] = []
  const rawDefs: Array<Record<string, unknown>> = []
  let toolChars = 0
  for (const tool of selection.tools.definitions) {
    const def = {
      name: tool.name,
      description: tool.description,
      inputSchema: tool.inputSchema,
      ...(tool.outputSchema === undefined ? {} : { outputSchema: tool.outputSchema }),
    }
    const payload = JSON.stringify(def)
    const chars = payload.length
    toolChars += chars
    tools.push({
      label: tool.name,
      source: `tool/${tool.name}`,
      chars,
      tokens: estimatePromptTokens(chars),
      ...(includeText ? { text: payload } : {}),
    })
    if (includeText) rawDefs.push(def)
  }

  return {
    available: true,
    source: "live",
    systemChars,
    systemTokens,
    toolChars,
    toolTokens: estimatePromptTokens(toolChars),
    toolCount: tools.length,
    system,
    tools,
    ...(includeText && rawDefs.length > 0 ? { toolsJson: JSON.stringify(rawDefs, null, 2) } : {}),
  }
})

/** Reconstructs system[0] + system[1] slices from persisted instruction_state blobs when the instance is cold. */
function buildColdPrompt(
  initialValues: Readonly<Record<string, string>> | undefined,
  blobs: ReadonlyMap<string, Schema.Json | null>,
  includeText: boolean,
  home: string,
): DetailedPrompt {
  const baseSystem = SessionSystemPrompt.make([])
  const system: DetailedSystemSlice[] = [
    {
      wire: "system[0]",
      label: "Base harness prompt",
      source: "core/system",
      category: "baseline",
      chars: baseSystem.length,
      tokens: estimatePromptTokens(baseSystem.length),
      meta: "default fallback",
      ref: { kind: "system_base", source: "core/system" },
      ...(includeText ? { text: baseSystem } : {}),
    },
  ]

  let sectionCount = 0
  let sectionChars = 0
  if (initialValues) {
    const keys = Object.keys(initialValues).toSorted(compareInstructionKeys)
    for (const key of keys) {
      const hash = initialValues[key]
      if (typeof hash !== "string") continue
      const value = blobs.get(hash)
      if (value === undefined) continue

      if (key === "core/instructions" || key === "core/cwd-instructions") {
        const split = buildInstructionFileSlices(key, value, includeText, home)
        if (split.length > 0) {
          sectionCount += 1
          sectionChars += split.reduce((sum, slice) => sum + slice.chars, 0) + (split.length - 1) * 2
          system.push(...split)
        }
        continue
      }

      const rendered = renderColdSource(key, value)
      if (!rendered) continue
      sectionCount += 1
      sectionChars += rendered.length
      system.push({
        wire: `system[1] · ${key}`,
        label: labelForInstructionSource(key),
        source: key,
        category: categoryForInstructionSource(key),
        chars: rendered.length,
        tokens: estimatePromptTokens(rendered.length),
        ref: refForInstructionSource(key),
        ...(includeText ? { text: rendered } : {}),
      })
    }
  }

  const joinedInstructionsChars = sectionCount > 0 ? sectionChars + (sectionCount - 1) * 2 : 0
  const systemChars = baseSystem.length + joinedInstructionsChars
  const systemTokens = estimatePromptTokens(baseSystem.length) + estimatePromptTokens(joinedInstructionsChars)

  return {
    available: false,
    source: "estimated",
    systemChars,
    systemTokens,
    toolChars: 0,
    toolTokens: 0,
    toolCount: 0,
    system,
    tools: [],
  }
}

function buildInstructionFileSlices(
  key: string,
  value: Schema.Json | undefined,
  includeText: boolean,
  home: string,
): ReadonlyArray<DetailedSystemSlice> {
  if (value === undefined || value === null) return []
  const rawList = Array.isArray(value) ? value : isRecord(value) ? [value] : []
  const slices: DetailedSystemSlice[] = []
  rawList.forEach((item, index) => {
    if (!isRecord(item)) return
    const filePath = typeof item.path === "string" ? item.path : ""
    const content = typeof item.content === "string" ? item.content : ""
    if (!filePath && !content) return
    const rendered = `Instructions from: ${filePath}\n${content}`
    const isGlobal = isGlobalAgentsPath(filePath, home)
    slices.push({
      wire: `system[1] · ${key}[${index}]`,
      label: shortPath(filePath) || "AGENTS.md",
      source: key,
      category: isGlobal ? "agents_global" : "agents_local",
      chars: rendered.length,
      tokens: estimatePromptTokens(rendered.length),
      meta: isGlobal ? "global" : "dir-scoped",
      ref: { kind: "instruction_agent", source: key, index, name: filePath || "AGENTS.md" },
      ...(includeText ? { text: rendered } : {}),
    })
  })
  return slices
}

function renderColdSource(key: string, value: Schema.Json): string | undefined {
  if (key.startsWith("api/")) {
    const entryKey = key.slice(4)
    const body = typeof value === "string" ? value : JSON.stringify(value, null, 2)
    return `<context key="${entryKey}">\n${body}\n</context>`
  }
  if (value === null) return undefined

  if (key === "core/codemode") {
    const decoded = Option.getOrUndefined(decodeCodeModeSummary(value))
    if (decoded) return CodeModeInstructions.render(decoded)
    return renderLegacyCodeMode(value)
  }
  if (key === "core/codemode-agents") {
    return typeof value === "string" && value.length > 0 ? value : undefined
  }
  if (key === "core/mcp-guidance" && Array.isArray(value)) {
    const entries = value.flatMap((item) => {
      if (!isRecord(item)) return []
      const server = typeof item.server === "string" ? item.server : ""
      const instructions = typeof item.instructions === "string" ? item.instructions : ""
      const lines = [`  <server name="${server}">`]
      if (item.codemode !== false) {
        lines.push(
          `    Use tools from this server through \`execute\` under \`tools[${JSON.stringify(McpTool.namespace(server))}]\`.`,
        )
      }
      lines.push(...instructions.split("\n").map((line) => `    ${line}`), "  </server>")
      return lines
    })
    return entries.length === 0 ? undefined : ["<mcp_instructions>", ...entries, "</mcp_instructions>"].join("\n")
  }
  if (key === "core/reference-guidance" && Array.isArray(value)) {
    const entries = value.flatMap((item) => {
      if (!isRecord(item)) return []
      const name = typeof item.name === "string" ? item.name : ""
      const refPath = typeof item.path === "string" ? item.path : ""
      const description = typeof item.description === "string" ? item.description : undefined
      return [
        "  <reference>",
        `    <name>${name}</name>`,
        `    <path>${refPath}</path>`,
        ...(description === undefined ? [] : [`    <description>${description}</description>`]),
        "  </reference>",
      ]
    })
    if (entries.length === 0) return undefined
    return [
      "Project references provide additional directories that can be accessed when relevant.",
      "<available_references>",
      ...entries,
      "</available_references>",
    ].join("\n")
  }
  if (key === "core/skill-guidance" && Array.isArray(value)) {
    const entries = value.flatMap((item) => {
      if (!isRecord(item)) return []
      const id = typeof item.id === "string" ? item.id : ""
      const name = typeof item.name === "string" ? item.name : ""
      const description = typeof item.description === "string" ? item.description : ""
      return [
        "  <skill>",
        `    <id>${id}</id>`,
        `    <name>${name}</name>`,
        `    <description>${description}</description>`,
        "  </skill>",
      ]
    })
    return [
      "Skills provide specialized instructions and workflows for specific tasks.",
      "Use the skill tool to load a skill when a task matches its description.",
      "The user may also invoke a skill directly. When that happens, its instructions appear in the conversation as a <skill_content> block, the same shape the skill tool returns. A skill that is already present this way does not need to be invoked again.",
      ...(entries.length === 0
        ? ["No skills are currently available."]
        : ["<available_skills>", ...entries, "</available_skills>"]),
    ].join("\n")
  }
  if (key === "core/machines/v2" && Array.isArray(value)) {
    const usable: string[] = []
    const blocked: string[] = []
    for (const item of value) {
      if (!isRecord(item) || typeof item.name !== "string") continue
      if (item.availability === "needs-you") blocked.push(item.name)
      else usable.push(item.name)
    }
    const lines = [
      ...(usable.length === 0
        ? []
        : [
            `Other machines are available: ${usable.join(", ")}.`,
            `Name one in a path, as in ${usable[0]}:/work/file, for the read, write, edit and patch tools, and as the shell tool's workdir to run a command there. Only these listed machines can be named in paths; use the shell tool (such as ssh) for any other host. A machine path is absolute or starts with ~/ for that machine's home. grep and glob cannot search another machine; run a search command there with the shell tool instead. A machine may be offline; the tool says so when it is.`,
          ]),
      ...(blocked.length === 0
        ? []
        : [`These machines can't be used until someone acts on that machine or this server: ${blocked.join(", ")}.`]),
    ]
    return lines.length === 0 ? undefined : lines.join("\n")
  }
  if (key === "core/date" && typeof value === "string") {
    return `Today's date: ${value}`
  }
  if (key === "core/environment" && typeof value === "string") {
    return `Here is some useful information about the environment you are running in:\n${value}`
  }
  if (key === "core/agent") {
    if (isRecord(value) && typeof value.active === "string" && value.active.length > 0) return value.active
    return typeof value === "string" && value.length > 0 ? value : undefined
  }
  return typeof value === "string" && value.length > 0 ? value : undefined
}

function renderLegacyCodeMode(value: Schema.Json): string | undefined {
  if (!isRecord(value) || !Array.isArray(value.namespaces)) return undefined
  const lines: string[] = ["# Code Mode", "", "## Code Mode tools (call only inside `execute`)", ""]
  for (const namespace of value.namespaces) {
    if (!isRecord(namespace)) continue
    const name = typeof namespace.name === "string" ? namespace.name : ""
    const description = typeof namespace.description === "string" ? namespace.description : ""
    const total = Array.isArray(namespace.tools)
      ? namespace.tools.length
      : typeof namespace.count === "number"
        ? Math.max(0, Math.round(namespace.count))
        : 0
    const entries = Array.isArray(namespace.entries) ? namespace.entries : []
    const shown = entries.length === 0 ? "none shown" : `${entries.length} shown`
    lines.push(`- ${name} (${total} tools, ${shown})${description ? ` // ${description}` : ""}`)
    for (const entry of entries) {
      if (isRecord(entry) && typeof entry.line === "string") lines.push(entry.line)
    }
  }
  return lines.join("\n")
}
