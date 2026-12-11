import type { JsonValue, SessionMessageAssistant, SessionMessageAssistantTool } from "@opencode/client/promise"
import { Match, Predicate } from "effect"
import { currentToolError, currentToolMetadata, currentToolOutput } from "../message/current-tool-state"
import { scriptChangePaths, toolName, toolStopped } from "../timeline/facts"
import { stripAnsi } from "../tools/ansi"

type Content = SessionMessageAssistant["content"][number]

type Tool = SessionMessageAssistantTool

type RepeatMetadata = { readonly repeatCount?: unknown }

type ExecuteCallsMetadata = { readonly toolCalls?: unknown }

type SyntheticMetadata = {
  fromExecute: true
  sourceCallID: string
  repeatCount?: number
  status?: "completed"
}

/** Maximum distinct (post-dedup) inner calls to flatten into normal timeline rows. Above this stays a Script row. */
export const FLATTEN_THRESHOLD = 10

export const CODEMODE_SEARCH_TOOL = "codemode_search"

export const CODEMODE_LLM_TOOL = "codemode_llm"

export type CollapsedExecuteCall = {
  tool: string
  status: "running" | "completed" | "error" | "interrupted"
  input: Record<string, JsonValue>
  count: number
  /** The call's own metadata, which its row shows as it would the call made directly. */
  metadata?: Record<string, JsonValue>
}

export type FlattenedExecutePart = {
  partID: string
  content: Tool
}

export type FlattenedExecuteResult = {
  flattened: boolean
  parts: FlattenedExecutePart[]
}

/** Splits a namespaced MCP/arbitrary tool name like `figma.get_frame` into raw namespace + method. */
export function splitToolNamespace(name: string): { namespace: string; method: string } | undefined {
  const dot = name.indexOf(".")

  if (dot <= 0 || dot === name.length - 1) return undefined

  return { namespace: name.slice(0, dot), method: name.slice(dot + 1) }
}

/** Reads the repeat count from a flattened tool's metadata, if > 1. */
export function repeatCountOf(metadata: RepeatMetadata | undefined): number | undefined {
  const value = metadata?.repeatCount

  return Predicate.isNumber(value) && value > 1 ? value : undefined
}

/** Step 1: normalize inner calls and collapse consecutive identical calls into a single entry with `count`. */
export function collapseExecuteCalls(tool: Tool): CollapsedExecuteCall[] {
  return collapseExecuteCallsFromMetadata(currentToolMetadata(tool))
}

/** Collapses consecutive identical calls directly from an execute tool's metadata object. */
export function collapseExecuteCallsFromMetadata(metadata: ExecuteCallsMetadata): CollapsedExecuteCall[] {
  const raw = metadata.toolCalls

  if (!Array.isArray(raw) || raw.length === 0) return []

  const result: CollapsedExecuteCall[] = []
  let previousKey = ""

  for (const item of raw) {
    const normalized = normalizeExecuteCall(item)

    if (!normalized) continue
    const key = `${normalized.tool}:${stableJson(normalized.input)}`
    const previous = result.at(-1)

    if (previous && key === previousKey) {
      previous.count += 1
      previous.status =
        previous.status === "running" || normalized.status === "running"
          ? "running"
          : normalized.status === "interrupted"
            ? previous.status
            : normalized.status
      previous.metadata = normalized.metadata ?? previous.metadata
      continue
    }

    previousKey = key
    result.push({ ...normalized, count: 1 })
  }

  return result
}

/** Step 2: decide whether an execute tool part flattens (1..K collapsed calls) or stays a Script row (0 or > K). */
export function shouldFlattenExecute(tool: Tool, collapsed: readonly CollapsedExecuteCall[]): boolean {
  if (tool.state.status === "streaming") return false

  return collapsed.length > 0 && collapsed.length <= FLATTEN_THRESHOLD
}

/**
 * Flattens an execute part into synthetic timeline tool parts when 1..K collapsed calls are present. With
 * `executeBlock` (`full_codemode`), every script stays one Execute block, so nothing flattens.
 */
export function flattenExecuteParts(tool: Tool, scriptDiffs = true, executeBlock = false): FlattenedExecuteResult {
  if (executeBlock) return { flattened: false, parts: [] }
  const collapsed = collapseExecuteCalls(tool)

  if (!shouldFlattenExecute(tool, collapsed)) return { flattened: false, parts: [] }

  const hasScriptFiles = scriptDiffs && scriptChangePaths(tool).length > 0
  const errorText = scriptRuntimeError(tool)
  const last = collapsed.findLastIndex((call) => call.status !== "interrupted")
  const errorOwner = last >= 0 && collapsed[last]?.status === "error" ? last : -1
  const images = toolImageParts(tool)
  const parts: FlattenedExecutePart[] = []

  collapsed.forEach((call, index) => {
    // Successful edit/write/patch calls are represented by scriptChangeItems (metadata.files) with full diffs.
    if (hasScriptFiles && isEditTool(call.tool) && call.status !== "error") return

    const partID = `${tool.id}:call:${index}`

    const callError =
      call.status === "error" ? (index === errorOwner && errorText ? errorText : `${call.tool} failed`) : undefined

    parts.push({
      partID,
      content: syntheticTool(tool, partID, call, callError),
    })
  })

  // Attach any image outputs from the execute call onto the last completed flattened part so they still render.
  if (images.length > 0) {
    const target = parts.findLast((part) => part.content.state.status === "completed")

    if (target && target.content.state.status === "completed") {
      target.content = {
        ...target.content,
        state: {
          ...target.content.state,
          content: [...(target.content.state.content ?? []), ...images],
        },
      }
    }
  }

  // If the script failed outside any call (or threw after a caught error), surface a script error card.
  if (errorText && errorOwner < 0) {
    const partID = `${tool.id}:error`

    parts.push({
      partID,
      content: {
        type: "tool",
        id: partID,
        name: "execute",
        state: {
          status: "error",
          input: {},
          error: { type: "ToolExecutionError", message: errorText },
          metadata: { fromExecute: true, sourceCallID: tool.id, scriptError: true },
        },
        time: tool.time,
      },
    })
  }

  return { flattened: true, parts }
}

const executeCallPattern = /^(.*?):call:(\d+)$/

const executeErrorSuffix = ":error"

/**
 * Resolves a synthetic flattened call or script error partID back to its synthetic tool part.
 * Falls back to `scriptDiffs = false` when a call was deduplicated against `metadata.files`,
 * so every caller resolves projected `edit`/`write`/`patch` rows identically regardless of flag state.
 */
export function resolveExecutePart(content: readonly Content[], partID: string): Tool | undefined {
  const scriptID = partID.endsWith(executeErrorSuffix)
    ? partID.slice(0, -executeErrorSuffix.length)
    : executeCallPattern.exec(partID)?.[1]

  if (!scriptID) return undefined

  const tool = content.find(
    (item): item is Tool => item.type === "tool" && item.id === scriptID && item.name === "execute",
  )

  if (!tool) return undefined

  return (
    flattenExecuteParts(tool, true).parts.find((part) => part.partID === partID)?.content ??
    flattenExecuteParts(tool, false).parts.find((part) => part.partID === partID)?.content
  )
}

/** Finds the parent `execute` tool part that emitted a flattened synthetic tool part, if any. */
export function findSourceExecute(content: readonly Content[], tool: Tool): Tool | undefined {
  const metadata = currentToolMetadata(tool)

  if (metadata.fromExecute !== true || !Predicate.isString(metadata.sourceCallID)) return undefined

  return content.find(
    (item): item is Tool => item.type === "tool" && item.name === "execute" && item.id === metadata.sourceCallID,
  )
}

/**
 * Compact structural signature for an execute part's flattening state.
 * Changes only when the projected row structure changes (e.g. a new distinct call arrives or status flips),
 * never when a polling loop increments ×N or a > K fan-out loop adds more calls.
 */
export function executeFlattenedSignature(tool: Tool, scriptDiffs = true, executeBlock = false): string {
  const result = flattenExecuteParts(tool, scriptDiffs, executeBlock)

  if (!result.flattened) return "script"

  return `flat:${result.parts.map((part) => `${part.partID}:${part.content.name}:${part.content.state.status}`).join("|")}`
}

/** Extracts a concise script-level runtime error message if the execute call failed (not user-stopped). */
export function scriptRuntimeError(tool: Tool): string | undefined {
  if (toolStopped(tool)) return undefined
  const metadata = currentToolMetadata(tool)

  if (tool.state.status !== "error" && metadata.error !== true) return undefined

  const raw = (tool.state.status === "error" ? currentToolError(tool) : undefined) || currentToolOutput(tool)

  const text = raw
    ? stripAnsi(raw)
        .replace(/^Error:\s*/, "")
        .trim()
    : ""

  return text || undefined
}

function syntheticTool(parent: Tool, partID: string, call: CollapsedExecuteCall, errorText?: string): Tool {
  const synthetic: SyntheticMetadata = {
    fromExecute: true,
    sourceCallID: parent.id,
  }

  if (call.count > 1) synthetic.repeatCount = call.count

  if (call.tool === "subagent" && call.status === "completed") synthetic.status = "completed"

  // A completed call's own metadata, so the row shows as the call made directly would (an MCP App view, say).
  const metadata = { ...(call.status === "completed" ? call.metadata : undefined), ...synthetic }

  const state = Match.value(call.status).pipe(
    Match.when("running", (): Tool["state"] => ({ status: "running", input: call.input, metadata })),
    Match.when("error", (): Tool["state"] => ({
      status: "error",
      input: call.input,
      error: { type: "ToolExecutionError", message: errorText ?? `${call.tool} failed` },
      metadata,
    })),
    Match.when("interrupted", (): Tool["state"] => ({
      status: "error",
      input: call.input,
      error: { type: "aborted", message: "Tool execution interrupted" },
      metadata,
    })),
    Match.when("completed", (): Tool["state"] => ({
      status: "completed",
      input: call.input,
      content: [{ type: "text", text: "" }],
      metadata,
    })),
    Match.exhaustive,
  )

  return {
    type: "tool",
    id: partID,
    name: call.tool,
    state,
    time: parent.time,
  }
}

function normalizeExecuteCall(raw: JsonValue): Omit<CollapsedExecuteCall, "count"> | undefined {
  if (!isJsonObject(raw) || !Predicate.isString(raw.tool)) return undefined

  const status = raw.status

  if (status !== "running" && status !== "completed" && status !== "error" && status !== "interrupted") return undefined

  const input = isJsonObject(raw.input) ? raw.input : {}

  if (raw.tool === "Bun") {
    const method = Predicate.isString(input.method) ? input.method : undefined

    if (method === "file") return { tool: "read", status, input: pickJson(input, ["path"]) }

    if (method === "write") return { tool: "write", status, input: pickJson(input, ["path"]) }

    if (method === "Glob" || method === "glob") {
      const pattern = input.pattern ?? input.path

      return { tool: "glob", status, input: pattern !== undefined ? { pattern } : {} }
    }

    return { tool: method ? `Bun.${method}` : "Bun", status, input }
  }

  if (raw.tool === "fetch") return { tool: "webfetch", status, input: pickJson(input, ["url", "method"]) }

  if (raw.tool === "search") return { tool: CODEMODE_SEARCH_TOOL, status, input: searchDisplayInput(input) }

  if (raw.tool === "agent") {
    const label = Predicate.isString(input.label) && input.label.trim() ? input.label.trim() : undefined
    const prompt = Predicate.isString(input.prompt) && input.prompt.trim() ? firstLine(input.prompt) : undefined
    const description = label ?? prompt
    const agentInput = { ...input }

    if (description) agentInput.description = description

    return {
      tool: "subagent",
      status,
      input: agentInput,
    }
  }

  if (raw.tool === "llm") return { tool: CODEMODE_LLM_TOOL, status, input }

  return { tool: toolName(raw.tool), status, input, metadata: isJsonObject(raw.metadata) ? raw.metadata : undefined }
}

function isEditTool(name: string): boolean {
  return name === "edit" || name === "write" || name === "patch"
}

function toolImageParts(tool: Tool) {
  if (!("content" in tool.state) || !tool.state.content) return []

  return tool.state.content.filter((item) => item.type === "file" && item.mime.startsWith("image/"))
}

function firstLine(text: string): string {
  const line = text.trim().split("\n")[0]?.trim() ?? ""

  return line.length > 120 ? `${line.slice(0, 119)}…` : line
}

// Search calls arrive as `{ requests: [...] }`; older sessions stored a single `{ query?, namespace? }`. A row shows the
// first request.
function searchDisplayInput(input: Record<string, JsonValue>) {
  if (!Array.isArray(input.requests)) return input

  const first = input.requests[0]

  if (Predicate.isString(first)) return { query: first }

  return isJsonObject(first) ? first : {}
}

function isJsonObject(value: JsonValue | undefined): value is Record<string, JsonValue> {
  return Predicate.isObject(value) && !Array.isArray(value)
}

function pickJson(input: Record<string, JsonValue>, keys: readonly string[]) {
  const out: { [key: string]: JsonValue } = {}

  for (const key of keys) {
    const value = input[key]

    if (value !== undefined) out[key] = value
  }

  return out
}

function stableJson(value: JsonValue | undefined): string {
  if (value === undefined) return "undefined"

  if (Array.isArray(value)) return `[${value.map(stableJson).join(",")}]`

  if (!isJsonObject(value)) return JSON.stringify(value)

  const keys = Object.keys(value).sort()

  return `{${keys.map((key) => `${JSON.stringify(key)}:${stableJson(value[key])}`).join(",")}}`
}
