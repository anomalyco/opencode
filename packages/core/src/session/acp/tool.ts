import type { ToolCallUpdate } from "@agentclientprotocol/sdk"
import type { FileDiff } from "@opencode/schema/file-diff"
import type { TodoTool } from "../../tool/plugin/todo.js"

export type ToolPermission =
  | { action: "shell"; command: string; cwd?: string }
  | { action: "webfetch"; url: string }
  | { action: "read"; paths: string[] }
  | { action: "edit"; paths: string[]; files: FileDiff.Info[] }

export type NormalizedTool = {
  name: string
  input: Record<string, unknown>
  permission?: ToolPermission
}

export type ToolResult = { text: string; metadata?: Record<string, unknown> }

export type ToolAdapter = {
  normalize: (update: ToolCallUpdate, cwd?: string) => NormalizedTool
  format: (name: string, update: ToolCallUpdate, input: Record<string, unknown>, cwd?: string) => ToolResult
  title?: (name: string, update: ToolCallUpdate, input: Record<string, unknown>) => string | undefined
  waitForInput?: (name: string, input: Record<string, unknown>) => boolean
}

// Unmapped ACP tools avoid colliding with OpenCode's built-in tool renderers.
const builtinToolNames = new Set([
  "read",
  "edit",
  "write",
  "patch",
  "apply_patch",
  "execute",
  "shell",
  "bash",
  "grep",
  "glob",
  "list",
  "webfetch",
  "websearch",
  "subagent",
  "task",
  "question",
  "skill",
  "todowrite",
  "todoread",
])

const kindNames: Record<string, string> = {
  read: "read_file",
  edit: "edit_file",
  delete: "delete_file",
  move: "move_file",
  search: "search_files",
  execute: "run_command",
  fetch: "fetch_url",
  other: "agent_tool",
}

export const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === "object" && value !== null && !Array.isArray(value)

function todoStatus(status: unknown): TodoTool.Info["status"] {
  if (status === "done" || status === "completed") return "completed"
  if (status === "in_progress") return "in_progress"
  if (status === "skipped" || status === "failed" || status === "cancelled") return "cancelled"
  return "pending"
}

export function parseTodos(items: unknown): TodoTool.Info[] | undefined {
  if (!Array.isArray(items)) return undefined
  const todos: TodoTool.Info[] = []
  for (const item of items) {
    if (!isRecord(item)) continue
    const content = firstString(item, "title", "content")
    if (!content) continue
    todos.push({ content, status: todoStatus(item.status) })
  }
  return todos
}

export function firstString(record: Record<string, unknown> | undefined, ...keys: string[]) {
  if (!record) return undefined
  for (const key of keys) {
    const value = record[key]
    if (typeof value === "string" && value.length > 0) return value
  }
  return undefined
}

export function firstDefinedString(record: Record<string, unknown> | undefined, ...keys: string[]) {
  if (!record) return undefined
  for (const key of keys) {
    const value = record[key]
    if (typeof value === "string") return value
  }
  return undefined
}

function fallbackToolName(update: ToolCallUpdate) {
  const raw = (update.name ?? kindNames[update.kind ?? ""] ?? update.kind ?? "agent_tool").replace(
    /[^a-zA-Z0-9_-]/g,
    "_",
  )
  if (!raw) return "agent_tool"
  const lower = raw.toLowerCase()
  if (builtinToolNames.has(lower)) return kindNames[lower] ?? `agent_${raw}`
  return raw
}

export function unmappedTool(update: ToolCallUpdate): NormalizedTool {
  const raw = isRecord(update.rawInput) ? update.rawInput : undefined
  return {
    name: fallbackToolName(update),
    input: {
      ...(raw ?? {}),
      ...(update.title ? { title: update.title } : {}),
      ...(update.locations?.length ? { locations: update.locations } : {}),
      ...(raw === undefined && update.rawInput !== undefined ? { input: update.rawInput } : {}),
    },
  }
}

export function extractText(content: ToolCallUpdate["content"]) {
  if (!Array.isArray(content)) return undefined
  const parts: string[] = []
  for (const item of content) {
    if (!isRecord(item) || item.type !== "content" || !isRecord(item.content)) continue
    if (item.content.type === "text" && typeof item.content.text === "string") parts.push(item.content.text)
  }
  return parts.length ? parts.join("\n") : undefined
}

export const unmappedTools: ToolAdapter = {
  normalize: unmappedTool,
  format: (_name, update) => ({
    text:
      extractText(update.content) ??
      JSON.stringify({ title: update.title, output: update.rawOutput, content: update.content }),
  }),
}
