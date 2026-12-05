import type { RequestPermissionRequest, SessionUpdate, ToolCallUpdate } from "@agentclientprotocol/sdk"
import { StreamEvent, ToolResultValue } from "@opencode/ai/effect"
import type { FileDiff } from "@opencode/schema/file-diff"
import path from "node:path"
import { fileDiff } from "../../tool/plugin/file-diff.js"
import { TodoTool } from "../../tool/plugin/todo.js"

type Ask = (request: RequestPermissionRequest, toolID: string, signal: AbortSignal) => Promise<boolean>
type Complete = (id: string, name: string, result: { text: string; metadata?: Record<string, unknown> }) => void

export const cancelled = () => ({ outcome: { outcome: "cancelled" as const } })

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

const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === "object" && value !== null && !Array.isArray(value)

function todoStatus(status: unknown): TodoTool.Info["status"] {
  if (status === "done" || status === "completed") return "completed"
  if (status === "in_progress") return "in_progress"
  if (status === "skipped" || status === "failed" || status === "cancelled") return "cancelled"
  return "pending"
}

function parseTodos(items: unknown): TodoTool.Info[] | undefined {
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

function firstString(record: Record<string, unknown> | undefined, ...keys: string[]) {
  if (!record) return undefined
  for (const key of keys) {
    const value = record[key]
    if (typeof value === "string" && value.length > 0) return value
  }
  return undefined
}

function firstNumber(record: Record<string, unknown> | undefined, ...keys: string[]) {
  if (!record) return undefined
  for (const key of keys) {
    const value = record[key]
    if (typeof value === "number" && Number.isFinite(value)) return value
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

function translateTool(update: ToolCallUpdate): { name: string; input: Record<string, unknown> } {
  const raw = isRecord(update.rawInput) ? update.rawInput : undefined
  const base: Record<string, unknown> = {
    ...(raw ?? {}),
    ...(update.title ? { title: update.title } : {}),
    ...(update.locations?.length ? { locations: update.locations } : {}),
    ...(raw === undefined && update.rawInput !== undefined ? { input: update.rawInput } : {}),
  }
  const nameLower = (update.name ?? "").toLowerCase()
  const kind = update.kind
  const locationPath = update.locations?.[0]?.path

  if (
    nameLower === "run_command" ||
    nameLower === "shell" ||
    nameLower === "bash" ||
    nameLower === "execute_command" ||
    kind === "execute"
  ) {
    const command = firstString(raw, "CommandLine", "command", "cmd") ?? (update.title?.trim() || undefined)
    const description = firstString(raw, "toolSummary", "description")
    if (command) {
      return {
        name: "shell",
        input: { ...base, command, ...(description ? { description } : {}) },
      }
    }
  }

  if (nameLower === "read_file" || nameLower === "read" || nameLower === "view_file" || kind === "read") {
    const path = firstString(raw, "Path", "path", "filePath", "file_path", "AbsolutePath") ?? locationPath
    if (path) {
      const offset = firstNumber(raw, "StartLine", "offset", "start_line")
      const endLine = firstNumber(raw, "EndLine", "end_line")
      const limit =
        firstNumber(raw, "limit") ??
        (offset !== undefined && endLine !== undefined && endLine >= offset ? endLine - offset + 1 : undefined)
      return {
        name: "read",
        input: {
          path,
          ...(offset !== undefined ? { offset } : {}),
          ...(limit !== undefined ? { limit } : {}),
        },
      }
    }
  }

  if (
    nameLower === "write_file" ||
    nameLower === "write_to_file" ||
    nameLower === "write" ||
    nameLower === "create_file"
  ) {
    const path = firstString(raw, "Path", "TargetFile", "path", "filePath", "file_path") ?? locationPath
    if (path) {
      const content = firstString(raw, "Content", "CodeContent", "content")
      return {
        name: "write",
        input: { ...base, path, filePath: path, ...(content !== undefined ? { content } : {}) },
      }
    }
  }

  if (
    nameLower === "edit_file" ||
    nameLower === "edit" ||
    nameLower === "replace_file_content" ||
    nameLower === "multi_replace_file_content" ||
    kind === "edit"
  ) {
    const path = firstString(raw, "Path", "TargetFile", "path", "filePath", "file_path") ?? locationPath
    if (path) {
      const oldString = firstString(raw, "Target", "TargetContent", "oldString", "old_string")
      const newString = firstString(raw, "Replacement", "ReplacementContent", "newString", "new_string")
      return {
        name: "edit",
        input: {
          ...base,
          path,
          filePath: path,
          ...(oldString !== undefined ? { oldString } : {}),
          ...(newString !== undefined ? { newString } : {}),
        },
      }
    }
  }

  if (nameLower === "grep_search" || nameLower === "grep" || nameLower === "search_files" || kind === "search") {
    const pattern = firstString(raw, "Query", "pattern", "query")
    const path = firstString(raw, "SearchPath", "path") ?? locationPath
    if (pattern) {
      return {
        name: "grep",
        input: { ...base, pattern, ...(path ? { path } : {}) },
      }
    }
  }

  if (nameLower === "find_by_name" || nameLower === "glob" || nameLower === "list_dir") {
    const pattern = firstString(raw, "Pattern", "pattern")
    const path = firstString(raw, "SearchDirectory", "DirectoryPath", "path") ?? locationPath
    if (nameLower === "list_dir" && !pattern && path) {
      return {
        name: "list",
        input: { ...base, path },
      }
    }
    if (pattern || path) {
      return {
        name: "glob",
        input: { ...base, ...(pattern ? { pattern } : {}), ...(path ? { path } : {}) },
      }
    }
  }

  if (nameLower === "read_url_content" || nameLower === "webfetch" || nameLower === "fetch_url" || kind === "fetch") {
    const url = firstString(raw, "Url", "url")
    if (url) return { name: "webfetch", input: { ...base, url } }
  }

  if (nameLower === "search_web" || nameLower === "websearch") {
    const query = firstString(raw, "query", "Query")
    if (query) return { name: "websearch", input: { ...base, query } }
  }

  if (
    nameLower === "update_steps" ||
    nameLower === TodoTool.name ||
    update.title?.trim().toLowerCase() === "update steps"
  ) {
    const todos = parseTodos(raw?.steps ?? raw?.todos)
    if (todos) return { name: TodoTool.name, input: { todos } }
  }

  return { name: fallbackToolName(update), input: base }
}

function relativeFile(file: string, cwd?: string) {
  if (!cwd || !path.isAbsolute(file)) return file
  const relative = path.relative(cwd, file)
  return relative && !relative.startsWith("..") && !path.isAbsolute(relative) ? relative : file
}

function extractDiffs(content: ToolCallUpdate["content"], cwd?: string) {
  if (!Array.isArray(content)) return []
  const files: (typeof FileDiff.Info.Type)[] = []
  for (const item of content) {
    if (!isRecord(item) || item.type !== "diff") continue
    if (typeof item.path !== "string" || typeof item.newText !== "string") continue
    const oldText = typeof item.oldText === "string" ? item.oldText : undefined
    files.push(
      fileDiff(relativeFile(item.path, cwd), oldText ?? "", item.newText, oldText === undefined ? "added" : "modified"),
    )
  }
  return files
}

function extractText(content: ToolCallUpdate["content"]) {
  if (!Array.isArray(content)) return undefined
  const parts: string[] = []
  for (const item of content) {
    if (!isRecord(item) || item.type !== "content" || !isRecord(item.content)) continue
    if (item.content.type === "text" && typeof item.content.text === "string") parts.push(item.content.text)
  }
  return parts.length ? parts.join("\n") : undefined
}

function extractRawText(raw: unknown) {
  if (typeof raw === "string") return raw
  if (!isRecord(raw)) return undefined
  return firstString(raw, "output", "stdout", "text", "content", "result", "message", "error")
}

function formatResult(
  name: string,
  update: ToolCallUpdate,
  input: Record<string, unknown>,
  cwd?: string,
): { text: string; metadata?: Record<string, unknown> } {
  if (name === TodoTool.name) {
    const todos = parseTodos(input.todos)
    if (todos) return { text: TodoTool.summarize(todos), metadata: { todos } }
  }
  const files = extractDiffs(update.content, cwd)
  if (files.length > 0) {
    const names = files.map((file) => file.file).join(", ")
    const text =
      name === "write"
        ? files[0].status === "added"
          ? `Created file successfully: ${names}`
          : `Wrote file successfully: ${names}`
        : `Edited ${names}`
    return { text, metadata: { files } }
  }
  if (name === "shell") {
    const raw = isRecord(update.rawOutput) ? update.rawOutput : undefined
    const exitCode = firstNumber(raw, "exit_code", "exitCode", "code")
    const outputText = extractRawText(update.rawOutput) ?? extractText(update.content) ?? ""
    const text =
      exitCode !== undefined && exitCode !== 0
        ? outputText
          ? `${outputText}\n[exit code: ${exitCode}]`
          : `[exit code: ${exitCode}]`
        : outputText
    return {
      text,
      metadata: {
        status: update.status === "failed" ? "failed" : "completed",
        ...(exitCode !== undefined ? { exit: exitCode } : {}),
      },
    }
  }
  if (
    name === "edit" &&
    typeof input.path === "string" &&
    typeof input.oldString === "string" &&
    typeof input.newString === "string"
  ) {
    const file = relativeFile(input.path, cwd)
    return {
      text: `Edited ${file}`,
      metadata: { files: [fileDiff(file, input.oldString, input.newString, "modified")] },
    }
  }
  const readable = extractText(update.content) ?? extractRawText(update.rawOutput)
  if (readable !== undefined) return { text: readable }
  if ((name === "edit" || name === "write") && typeof input.path === "string") {
    const file = relativeFile(input.path, cwd)
    return { text: name === "write" ? `Wrote file successfully: ${file}` : `Edited ${file}` }
  }
  return {
    text: JSON.stringify({
      title: update.title,
      output: update.rawOutput,
      content: update.content,
    }),
  }
}

export function output(
  emit: (event: StreamEvent) => void,
  ask: Ask,
  progress: (id: string, update: ToolCallUpdate) => void,
  signal: AbortSignal,
  options?: { cwd?: string; complete?: Complete },
) {
  const tools = new Map<
    string,
    { id: string; name: string; input: Record<string, unknown>; settled: boolean; update: ToolCallUpdate }
  >()
  let active: { type: "text" | "reasoning"; id: string } | undefined
  const end = () => {
    if (!active) return
    emit(active.type === "text" ? StreamEvent.textEnd({ id: active.id }) : StreamEvent.reasoningEnd({ id: active.id }))
    active = undefined
  }
  const tool = (update: ToolCallUpdate) => {
    end()
    let entry = tools.get(update.toolCallId)
    if (!entry) {
      const translated = translateTool(update)
      entry = {
        id: crypto.randomUUID(),
        name: translated.name,
        input: translated.input,
        update,
        settled: false,
      }
      tools.set(update.toolCallId, entry)
      emit(
        StreamEvent.toolCall({
          id: entry.id,
          name: entry.name,
          providerExecuted: true,
          input: translated.input,
        }),
      )
    }
    if (entry.settled) return entry.id
    entry.update = {
      ...entry.update,
      ...update,
      ...(update.content === undefined && entry.update.content !== undefined ? { content: entry.update.content } : {}),
      ...(update.rawOutput === undefined && entry.update.rawOutput !== undefined
        ? { rawOutput: entry.update.rawOutput }
        : {}),
    }
    if (entry.update.status !== "completed" && entry.update.status !== "failed") {
      progress(entry.id, entry.update)
      return entry.id
    }
    entry.settled = true
    const formatted = formatResult(entry.name, entry.update, entry.input, options?.cwd)
    if (entry.update.status === "completed" && options?.complete) {
      options.complete(entry.id, entry.name, formatted)
      return entry.id
    }
    emit(
      StreamEvent.toolResult({
        id: entry.id,
        name: entry.name,
        providerExecuted: true,
        result: ToolResultValue.make(formatted.text, entry.update.status === "failed" ? "error" : "text"),
      }),
    )
    return entry.id
  }
  return {
    update(update: SessionUpdate) {
      if (signal.aborted) return
      if (update.sessionUpdate === "tool_call" || update.sessionUpdate === "tool_call_update") {
        tool(update)
        return
      }
      if (update.sessionUpdate === "plan") {
        const todos = parseTodos(update.entries)
        if (!todos) return
        end()
        const id = crypto.randomUUID()
        emit(StreamEvent.toolCall({ id, name: TodoTool.name, providerExecuted: true, input: { todos } }))
        const summary = TodoTool.summarize(todos)
        if (options?.complete) {
          options.complete(id, TodoTool.name, { text: summary, metadata: { todos } })
          return
        }
        emit(
          StreamEvent.toolResult({
            id,
            name: TodoTool.name,
            providerExecuted: true,
            result: ToolResultValue.make(summary, "text"),
          }),
        )
        return
      }
      if (update.sessionUpdate !== "agent_message_chunk" && update.sessionUpdate !== "agent_thought_chunk") return
      if (update.content.type !== "text" || !update.content.text) return
      const type = update.sessionUpdate === "agent_message_chunk" ? "text" : "reasoning"
      if (active?.type !== type) {
        end()
        active = { type, id: crypto.randomUUID() }
        emit(type === "text" ? StreamEvent.textStart({ id: active.id }) : StreamEvent.reasoningStart({ id: active.id }))
      }
      const delta = { id: active.id, text: update.content.text }
      emit(type === "text" ? StreamEvent.textDelta(delta) : StreamEvent.reasoningDelta(delta))
    },
    async permission(request: RequestPermissionRequest) {
      if (signal.aborted) return cancelled()
      const options = request.options
      const allow = options.find((option) => option.kind === "allow_once")
      const reject = options.find((option) => option.kind === "reject_once")
      const id = tool(request.toolCall)
      const allowed = allow && (await ask(request, id, signal))
      if (signal.aborted) return cancelled()
      const option = allowed ? allow : reject
      return option ? { outcome: { outcome: "selected" as const, optionId: option.optionId } } : cancelled()
    },
    end,
  }
}
