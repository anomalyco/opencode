import type { JsonValue, SessionMessageAssistant, SessionMessageAssistantTool } from "@opencode/client/promise"
import { Predicate } from "effect"
import {
  currentToolError,
  currentToolMetadata,
  currentToolOutput,
} from "../message/current-tool-state"
import { scriptChangePaths, toolName, toolStopped } from "../timeline/facts"
import { stripAnsi } from "../tools/ansi"

type Content = SessionMessageAssistant["content"][number]
type Tool = SessionMessageAssistantTool

/** Maximum distinct (post-dedup) inner calls to flatten into normal timeline rows. Above this stays a Script row. */
export const FLATTEN_THRESHOLD = 10

export const CODEMODE_SEARCH_TOOL = "codemode_search"
export const CODEMODE_LLM_TOOL = "codemode_llm"

export type CollapsedExecuteCall = {
  tool: string
  status: "running" | "completed" | "error"
  input: Record<string, JsonValue>
  count: number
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
export function repeatCountOf(metadata: Record<string, unknown> | undefined): number | undefined {
  const value = metadata?.repeatCount

  return Predicate.isNumber(value) && value > 1 ? value : undefined
}

/** Step 1: normalize inner calls and collapse consecutive identical calls into a single entry with `count`. */
export function collapseExecuteCalls(tool: Tool): CollapsedExecuteCall[] {
  return collapseExecuteCallsFromMetadata(currentToolMetadata(tool))
}

/** Collapses consecutive identical calls directly from an execute tool's metadata object. */
export function collapseExecuteCallsFromMetadata(metadata: Record<string, unknown>): CollapsedExecuteCall[] {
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
      previous.status = previous.status === "running" || normalized.status === "running" ? "running" : normalized.status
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

/** Flattens an execute part into synthetic timeline tool parts when 1..K collapsed calls are present. */
export function flattenExecuteParts(tool: Tool, scriptDiffs = true): FlattenedExecuteResult {
  const collapsed = collapseExecuteCalls(tool)

  if (!shouldFlattenExecute(tool, collapsed)) return { flattened: false, parts: [] }

  const hasScriptFiles = scriptDiffs && scriptChangePaths(tool).length > 0
  const errorText = scriptRuntimeError(tool)
  const lastCallFailed = collapsed.at(-1)?.status === "error"
  const images = toolImageParts(tool)
  const parts: FlattenedExecutePart[] = []

  collapsed.forEach((call, index) => {
    // Successful edit/write/patch calls are represented by scriptChangeItems (metadata.files) with full diffs.
    if (hasScriptFiles && isEditTool(call.tool) && call.status !== "error") return

    const partID = `${tool.id}:call:${index}`
    const callError =
      call.status === "error"
        ? index === collapsed.length - 1 && errorText
          ? errorText
          : `${call.tool} failed`
        : undefined

    parts.push({
      partID,
      content: syntheticTool(tool, partID, call, callError),
    })
  })

  // Attach any image outputs from the execute call onto the last emitted flattened part so they still render.
  if (images.length > 0 && parts.length > 0) {
    const last = parts.at(-1)!
    if (last.content.state.status === "completed") {
      last.content = {
        ...last.content,
        state: {
          ...last.content.state,
          content: [...(last.content.state.content ?? []), ...images],
        },
      }
    }
  }

  // If the script failed outside any call (or threw after a caught error), surface a script error card.
  if (errorText && !lastCallFailed) {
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
          metadata: { fromExecute: true, scriptError: true },
        },
        time: tool.time,
      },
    })
  }

  return { flattened: true, parts }
}

const executeCallPattern = /^(.*?):call:(\d+)$/
const executeErrorSuffix = ":error"

/** Whether a partID refers to a synthetic flattened call or script error emitted from an execute part. */
export function isExecuteFlattenedPartID(partID: string): boolean {
  return executeCallPattern.test(partID) || partID.endsWith(executeErrorSuffix)
}

/** Resolves a synthetic flattened call or script error partID back to its synthetic tool part. */
export function resolveExecutePart(content: readonly Content[], partID: string, scriptDiffs = true): Tool | undefined {
  if (partID.endsWith(executeErrorSuffix)) {
    const scriptID = partID.slice(0, -executeErrorSuffix.length)
    const tool = content.find((item): item is Tool => item.type === "tool" && item.id === scriptID && item.name === "execute")

    if (!tool) return undefined

    return flattenExecuteParts(tool, scriptDiffs).parts.find((part) => part.partID === partID)?.content
  }

  const match = executeCallPattern.exec(partID)

  if (!match) return undefined
  const scriptID = match[1]
  const tool = content.find((item): item is Tool => item.type === "tool" && item.id === scriptID && item.name === "execute")

  if (!tool) return undefined

  return flattenExecuteParts(tool, scriptDiffs).parts.find((part) => part.partID === partID)?.content
}

/**
 * Compact structural signature for an execute part's flattening state.
 * Changes only when the projected row structure changes (e.g. a new distinct call arrives or status flips),
 * never when a polling loop increments ×N or a > K fan-out loop adds more calls.
 */
export function executeFlattenedSignature(tool: Tool, scriptDiffs = true): string {
  const result = flattenExecuteParts(tool, scriptDiffs)

  if (!result.flattened) return "script"

  return `flat:${result.parts.map((part) => `${part.partID}:${part.content.name}:${part.content.state.status}`).join("|")}`
}

/** Extracts a concise script-level runtime error message if the execute call failed (not user-stopped). */
export function scriptRuntimeError(tool: Tool): string | undefined {
  if (toolStopped(tool)) return undefined
  const metadata = currentToolMetadata(tool)

  if (tool.state.status !== "error" && metadata.error !== true) return undefined

  const raw = (tool.state.status === "error" ? currentToolError(tool) : undefined) || currentToolOutput(tool)
  const text = raw ? stripAnsi(raw).replace(/^Error:\s*/, "").trim() : ""

  return text || undefined
}

function syntheticTool(parent: Tool, partID: string, call: CollapsedExecuteCall, errorText?: string): Tool {
  const metadata: Record<string, JsonValue> = {
    fromExecute: true,
    sourceCallID: parent.id,
    ...(call.count > 1 ? { repeatCount: call.count } : {}),
    ...(call.tool === "subagent" && call.status === "completed" ? { status: "completed" } : {}),
  }

  const state: Tool["state"] =
    call.status === "running"
      ? { status: "running", input: call.input, metadata }
      : call.status === "error"
        ? {
            status: "error",
            input: call.input,
            error: { type: "ToolExecutionError", message: errorText ?? `${call.tool} failed` },
            metadata,
          }
        : {
            status: "completed",
            input: call.input,
            content: [{ type: "text", text: "" }],
            metadata,
          }

  return {
    type: "tool",
    id: partID,
    name: call.tool,
    state,
    time: parent.time,
  }
}

function normalizeExecuteCall(raw: unknown): Omit<CollapsedExecuteCall, "count"> | undefined {
  if (!Predicate.isObject(raw) || !Predicate.isString(raw.tool)) return undefined

  const status = raw.status

  if (status !== "running" && status !== "completed" && status !== "error") return undefined

  const input = toJsonObject(raw.input)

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

  if (raw.tool === "search") return { tool: CODEMODE_SEARCH_TOOL, status, input }

  if (raw.tool === "agent") {
    const label = Predicate.isString(input.label) && input.label.trim() ? input.label.trim() : undefined
    const prompt = Predicate.isString(input.prompt) && input.prompt.trim() ? firstLine(input.prompt) : undefined
    const description = label ?? prompt

    return {
      tool: "subagent",
      status,
      input: {
        ...input,
        ...(description ? { description } : {}),
      },
    }
  }

  if (raw.tool === "llm") return { tool: CODEMODE_LLM_TOOL, status, input }

  return { tool: toolName(raw.tool), status, input }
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

function toJsonObject(value: unknown): Record<string, JsonValue> {
  if (!Predicate.isObject(value)) return {}

  return value as Record<string, JsonValue>
}

function pickJson(input: Record<string, JsonValue>, keys: readonly string[]): Record<string, JsonValue> {
  const out: Record<string, JsonValue> = {}

  for (const key of keys) {
    const value = input[key]
    if (value !== undefined) out[key] = value
  }

  return out
}

function stableJson(value: unknown): string {
  if (value === null || typeof value !== "object") return JSON.stringify(value)

  if (Array.isArray(value)) return `[${value.map(stableJson).join(",")}]`

  const keys = Object.keys(value).sort()

  return `{${keys.map((key) => `${JSON.stringify(key)}:${stableJson((value as Record<string, unknown>)[key])}`).join(",")}}`
}
