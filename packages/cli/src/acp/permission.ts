import { constants } from "node:fs"
import { open, realpath } from "node:fs/promises"
import type { PermissionOption, SessionUpdate } from "@agentclientprotocol/sdk"
import type { OpenCodeClient, OpenCodeEvent } from "@opencode/client/effect"
import { FileDiff } from "@opencode/schema/file-diff"
import type { Permission } from "@opencode/schema/permission"
import type { Session } from "@opencode/schema/session"
import { FSUtil } from "@opencode/util/fs-util"
import { LineDiff } from "@opencode/util/line-diff"
import { Patch } from "@opencode/util/patch"
import { applyPatch, parsePatch, reversePatch, type StructuredPatch } from "diff"
import { Effect, Option, Schema } from "effect"
import { ACPChild } from "./child"
import { ACPClient } from "./client"
import type { ACPConnection } from "./connection"
import {
  absolutePath,
  canonicalName,
  filePath,
  patchHunks,
  pendingToolCall,
  stringValue,
  toLocations,
  type DiffSource,
  type ToolInput,
} from "./tool"

type PermissionEvent = Extract<OpenCodeEvent, { type: "permission.asked" }>
type Tool = { readonly id: string; readonly name: string; readonly input: ToolInput }
type Preview = ReturnType<typeof diff>

type Input = {
  readonly client: OpenCodeClient
  readonly connection: ACPConnection.Interface
  readonly event: PermissionEvent
  readonly sessionID: Session.ID
  readonly clientSessionID: string
  readonly cwd: string
  readonly tool?: Tool
  readonly child?: ACPChild.Session
}

const options: PermissionOption[] = [
  { optionId: "once", kind: "allow_once", name: "Allow once" },
  { optionId: "always", kind: "allow_always", name: "Always allow" },
  { optionId: "reject", kind: "reject_once", name: "Reject" },
]

const MAX_PREVIEW_BYTES = 1024 * 1024
const PREVIEW_CONCURRENCY = 8
const PREVIEW_OPEN_FLAGS = constants.O_RDONLY | (constants.O_NONBLOCK ?? 0) | (constants.O_NOFOLLOW ?? 0)
const previewDecoder = new TextDecoder("utf-8")

const decodeFiles = Schema.decodeUnknownOption(Schema.Array(FileDiff.Info))

export const ask = Effect.fnUntraced(function* (input: Input) {
  const toolName = input.tool?.name ?? input.event.data.action
  const toolInput = input.tool?.input ?? input.event.data.metadata ?? {}
  const previews = yield* permissionPreviews(toolName, toolInput, input.event.data.metadata, input.cwd).pipe(
    Effect.orElseSucceed((): Preview[] => []),
  )
  const title = permissionTitle(toolName, toolInput, previews)
  // A plugin's permission hook can explain why it asks; show that reason above any previews.
  const content = [
    ...(input.event.data.message
      ? [{ type: "content" as const, content: { type: "text" as const, text: input.event.data.message } }]
      : []),
    ...previews,
  ]
  const toolCall = pendingToolCall({
    toolCallId: ACPChild.toolCallID(input.child, input.tool?.id ?? input.event.data.id),
    toolName,
    state: { input: toolInput, title: title ? ACPChild.prefixTitle(input.child, title) : input.child?.title },
    cwd: input.cwd,
  })
  const result = yield* input.connection.requestPermission({
    sessionId: input.clientSessionID,
    toolCall: {
      ...toolCall,
      name: input.tool?.name,
      rawInput: input.tool ? toolCall.rawInput : undefined,
      locations: permissionLocations(toolName, toolInput, input.event.data, input.cwd),
      ...(content.length > 0 ? { content } : {}),
      ...(input.child ? { _meta: ACPChild.meta(input.child) } : {}),
    },
    options: input.event.data.save?.length ? options : options.filter((o) => o.kind !== "allow_always"),
  })
  const selected = result.outcome.outcome === "selected" ? result.outcome.optionId : undefined
  return selected === "once" || selected === "always" ? selected : "reject"
})

export function respond(input: Input, decision: Permission.Reply) {
  return input.client.permission.reply({ sessionID: input.sessionID, requestID: input.event.data.id, decision }).pipe(
    Effect.catchTag("PermissionNotFoundError", () => Effect.void),
    Effect.catch(ACPClient.classify),
  )
}

export const withCompletedDiffs = Effect.fnUntraced(function* (
  update: SessionUpdate,
  source: DiffSource | undefined,
  cwd: string,
) {
  if (!source || update.sessionUpdate !== "tool_call_update") return update
  // A script lists each change it made, some without a diff, and the same file more than once; rebuilding them from the
  // file on disk would show its final text for every change.
  if (canonicalName(source.toolName) === "execute") return update
  const hunks = canonicalName(source.toolName) === "patch" ? patchHunks(source.input) : []
  const diffs = yield* Effect.forEach(
    Option.getOrElse(decodeFiles(source.metadata?.files), () => []),
    (file) =>
      Effect.gen(function* () {
        const path = absolutePath(file.file, cwd)
        const newText = file.status === "deleted" ? "" : yield* Effect.tryPromise(() => Bun.file(path).text())
        if (file.status === "added") return [diff(path, null, newText)]
        // A file name with a newline breaks the patch header, and `parsePatch` throws on it.
        const recorded = (yield* Effect.try(() => parsePatch(file.patch)))[0]
        if (!recorded) return []
        const oldText = yield* Effect.try(() => applyPatch(newText, reversePatch(recorded)))
        if (oldText !== false) return [diff(path, oldText, newText)]
        // Core trims indentation from patch-tool diffs, so rebuild those from its hunks and keep them if the ranges agree.
        const hunk = hunks.find(
          (item) => item.type === "update" && absolutePath(item.movePath ?? item.path, cwd) === path,
        )
        if (hunk?.type !== "update" || hunk.chunks.some((chunk) => !chunk.oldLines.length || !chunk.newLines.length))
          return []
        const chunks = hunk.chunks.map((chunk) => ({ ...chunk, oldLines: chunk.newLines, newLines: chunk.oldLines }))
        const rebuilt = (yield* Effect.try(() => Patch.derive(hunk.path, chunks, newText))).content
        return ranges(yield* Effect.try(() => LineDiff.bounded(path, rebuilt, newText))) === ranges(recorded)
          ? [diff(path, rebuilt, newText)]
          : []
      }).pipe(Effect.orElseSucceed((): Preview[] => [])),
    { concurrency: "unbounded" },
  ).pipe(Effect.map((items) => items.flat()))
  return diffs.length === 0 ? update : { ...update, content: [...(update.content ?? []), ...diffs] }
})

function ranges(patch: StructuredPatch) {
  return patch.hunks.map((hunk) => `${hunk.oldStart},${hunk.oldLines},${hunk.newStart},${hunk.newLines}`).join(" ")
}

const readPreviewText = Effect.fnUntraced(function* (path: string, cwd: string) {
  const root = yield* Effect.tryPromise(() => realpath(cwd))
  const target = yield* Effect.tryPromise(() => realpath(path))
  if (!FSUtil.contains(root, target)) return undefined
  return yield* Effect.tryPromise(async (signal) => {
    if (signal.aborted) return undefined
    const handle = await open(target, PREVIEW_OPEN_FLAGS)
    try {
      if (signal.aborted) return undefined
      const info = await handle.stat()
      if (!info.isFile() || info.size > MAX_PREVIEW_BYTES) return undefined
      const limit = Math.min(Math.max(info.size, 0) + 1, MAX_PREVIEW_BYTES + 1)
      const buffer = Buffer.alloc(limit)
      let offset = 0
      while (offset < limit) {
        if (signal.aborted) return undefined
        const chunk = await handle.read(buffer, offset, limit - offset, null)
        if (chunk.bytesRead === 0) break
        offset += chunk.bytesRead
      }
      if (offset === limit) return undefined
      return previewDecoder.decode(buffer.subarray(0, offset))
    } finally {
      await handle.close()
    }
  })
})

// Core trims the patch tool's diffs for display, which breaks `applyPatch`, so its previews come from its own hunks.
const permissionPreviews = Effect.fnUntraced(function* (
  toolName: string,
  input: ToolInput,
  metadata: ToolInput | undefined,
  cwd: string,
) {
  if (canonicalName(toolName) === "patch") return yield* patchPreviews(input, cwd)
  const files = Option.getOrElse(decodeFiles(metadata?.files), () => [])
  const previews = yield* Effect.forEach(
    files,
    (file) =>
      Effect.gen(function* () {
        const path = absolutePath(file.file, cwd)
        const oldText = file.status === "added" ? null : yield* readPreviewText(path, cwd)
        if (oldText === undefined) return []
        const newText = yield* Effect.try(() => applyPatch(oldText ?? "", file.patch))
        return newText === false ? [] : [diff(path, oldText, newText)]
      }).pipe(Effect.orElseSucceed((): Preview[] => [])),
    { concurrency: PREVIEW_CONCURRENCY },
  )
  return previews.flat()
})

function patchPreviews(input: ToolInput, cwd: string) {
  return Effect.forEach(
    patchHunks(input),
    (hunk) =>
      Effect.gen(function* () {
        const path = absolutePath(hunk.path, cwd)
        if (hunk.type === "add") return [diff(path, null, hunk.contents)]
        const oldText = yield* readPreviewText(path, cwd)
        if (oldText === undefined) return []
        if (hunk.type === "delete") return [diff(path, oldText, "")]
        const derived = yield* Effect.try(() => Patch.derive(hunk.path, hunk.chunks, oldText))
        return [diff(hunk.movePath ? absolutePath(hunk.movePath, cwd) : path, oldText, derived.content)]
      }).pipe(Effect.orElseSucceed((): Preview[] => [])),
    { concurrency: PREVIEW_CONCURRENCY },
  ).pipe(Effect.map((items) => items.flat()))
}

function diff(path: string, oldText: string | null, newText: string) {
  return { type: "diff" as const, path, oldText, newText }
}

function permissionTitle(toolName: string, input: ToolInput, previews: ReadonlyArray<Preview>) {
  const name = canonicalName(toolName)
  const count = Math.max(previews.length, name === "patch" ? patchHunks(input).length : 0)
  if (count > 1) return `${count} files`
  switch (name) {
    case "external_directory":
      return stringValue(input.description) ?? stringValue(input.command) ?? stringValue(input.parentDir)
    case "webfetch":
      return stringValue(input.url)
    case "websearch":
      return stringValue(input.query)
    case "grep":
    case "glob":
      return stringValue(input.pattern)
    case "read":
    case "edit":
    case "write":
    case "patch":
      return filePath(input) ?? previews[0]?.path
    default:
      return undefined
  }
}

function permissionLocations(toolName: string, input: ToolInput, ask: PermissionEvent["data"], cwd: string) {
  const locations = toLocations(toolName, input, cwd)
  if (locations.length > 0 || !PathActions.has(ask.action)) return locations
  const paths = ask.resources.flatMap((resource) => {
    const path = resource.endsWith("/*") ? resource.slice(0, -2) : resource
    return path && !/[*?]/.test(path) ? [absolutePath(path, cwd)] : []
  })
  return Array.from(new Set(paths), (path) => ({ path }))
}

const PathActions = new Set(["read", "edit", "external_directory"])

export * as ACPPermission from "./permission"
