import type { PermissionOption, SessionUpdate } from "@agentclientprotocol/sdk"
import type { OpenCodeClient, OpenCodeEvent } from "@opencode/client/effect"
import { FileDiff } from "@opencode/schema/file-diff"
import type { Permission } from "@opencode/schema/permission"
import { AbsolutePath } from "@opencode/schema/schema"
import type { Session } from "@opencode/schema/session"
import { FSUtil } from "@opencode/util/fs-util"
import { LineDiff } from "@opencode/util/line-diff"
import { Patch } from "@opencode/util/patch"
import { applyPatch, parsePatch, reversePatch, type StructuredPatch } from "diff"
import { Effect, Option, Schema } from "effect"
import { constants } from "node:fs"
import { open, realpath } from "node:fs/promises"
import { parse, resolve } from "node:path"
import { ACPChild } from "./child"
import { ACPClient } from "./client"
import type { ACPConnection } from "./connection"
import { ACPDirectories } from "./directories"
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

const decodeFiles = Schema.decodeUnknownOption(Schema.Array(FileDiff.Info))

export const ask = Effect.fnUntraced(function* (input: Input) {
  const toolName = input.tool?.name ?? input.event.data.action
  const toolInput = input.tool?.input ?? input.event.data.metadata ?? {}
  // Previews read the target files from disk. An external_directory ask is the user deciding whether those files may be
  // touched at all, so reading them for its preview would expose their contents before that approval.
  const previews =
    input.event.data.action === "external_directory"
      ? []
      : yield* permissionPreviews(
          toolName,
          toolInput,
          input.event.data.metadata,
          input.cwd,
          // Only asks that read a file look up the session's directories.
          yield* Effect.cached(previewRoots(input)),
        ).pipe(Effect.orElseSucceed((): Preview[] => []))
  const title = permissionTitle(toolName, toolInput, input.event.data.metadata, previews, input.cwd)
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
        const chunks = hunk.chunks.map((chunk) => ({
          ...chunk,
          oldLines: chunk.newLines,
          newLines: chunk.oldLines,
          contextLines: chunk.contextLines?.map(([oldIndex, newIndex]) => [newIndex, oldIndex] as const),
        }))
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

// Core trims the patch tool's diffs for display, which breaks `applyPatch`, so its previews come from its own hunks.
const permissionPreviews = Effect.fnUntraced(function* (
  toolName: string,
  input: ToolInput,
  metadata: ToolInput | undefined,
  cwd: string,
  roots: Effect.Effect<readonly string[]>,
) {
  if (canonicalName(toolName) === "patch") return yield* patchPreviews(input, cwd, roots)
  const files = Option.getOrElse(decodeFiles(metadata?.files), () => [])
  const previews = yield* Effect.forEach(
    files,
    (file) =>
      Effect.gen(function* () {
        const path = absolutePath(file.file, cwd)
        const oldText = file.status === "added" ? null : yield* previewText(path, yield* roots)
        const newText = yield* Effect.try(() => applyPatch(oldText ?? "", file.patch))
        return newText === false ? [] : [diff(path, oldText, newText)]
      }).pipe(Effect.orElseSucceed((): Preview[] => [])),
    { concurrency: PreviewConcurrency },
  )
  return previews.flat()
})

function patchPreviews(input: ToolInput, cwd: string, roots: Effect.Effect<readonly string[]>) {
  return Effect.forEach(
    patchHunks(input),
    (hunk) =>
      Effect.gen(function* () {
        const path = absolutePath(hunk.path, cwd)
        if (hunk.type === "add") return [diff(path, null, hunk.contents)]
        const oldText = yield* previewText(path, yield* roots)
        if (hunk.type === "delete") return [diff(path, oldText, "")]
        const derived = yield* Effect.try(() => Patch.derive(hunk.path, hunk.chunks, oldText))
        return [diff(hunk.movePath ? absolutePath(hunk.movePath, cwd) : path, oldText, derived.content)]
      }).pipe(Effect.orElseSucceed((): Preview[] => [])),
    { concurrency: PreviewConcurrency },
  ).pipe(Effect.map((items) => items.flat()))
}

const PreviewConcurrency = 8
const PreviewMaxBytes = 1024 * 1024

// The directories core treats as inside the session, so their files never need an external_directory approval: the
// session's cwd, the client's additional directories, and the project root unless it is a filesystem root. A lookup that
// fails leaves its directories out, which only drops previews.
const previewRoots = Effect.fnUntraced(function* (input: Input) {
  const [project, additional] = yield* Effect.all(
    [
      input.client.location.get({ location: { directory: AbsolutePath.make(input.cwd) } }).pipe(
        Effect.flatMap((location) => resolveRoot(location.project.directory)),
        Effect.map((root) => (root === parse(root).root ? [] : [root])),
        Effect.orElseSucceed((): string[] => []),
      ),
      ACPClient.decodeSessionID(input.clientSessionID).pipe(
        Effect.flatMap((sessionID) => input.client.session.get({ sessionID })),
        Effect.map(ACPDirectories.list),
        Effect.orElseSucceed((): string[] => []),
      ),
    ],
    { concurrency: "unbounded" },
  )
  const directories = yield* Effect.forEach([input.cwd, ...additional], resolveRoot, { concurrency: "unbounded" })
  return [...new Set([...directories, ...project])]
})

function resolveRoot(directory: string) {
  const resolved = resolve(directory)
  return Effect.tryPromise(() => realpath(resolved)).pipe(Effect.orElseSucceed(() => resolved))
}

// Previews are built before the user answers, so they only read regular files of bounded size whose real path, after
// symlinks, stays inside one of the session's directories. Anything else fails, and its preview is left out.
function previewText(file: string, roots: readonly string[]) {
  return Effect.tryPromise(async () => {
    const target = await realpath(file)
    if (!roots.some((root) => FSUtil.contains(root, target)))
      throw new Error("preview target is outside the session directories")
    // Open once without following a leaf symlink, then stat and read a bounded amount from that descriptor.
    const flags = constants.O_RDONLY | (process.platform === "win32" ? 0 : constants.O_NONBLOCK | constants.O_NOFOLLOW)
    const handle = await open(target, flags)
    try {
      const info = await handle.stat()
      if (!info.isFile()) throw new Error("preview target is not a regular file")
      if (info.size > PreviewMaxBytes) throw new Error("preview target is too large")
      const content = Buffer.alloc(info.size)
      let offset = 0
      while (offset < content.length) {
        const read = await handle.read(content, offset, content.length - offset, offset)
        if (read.bytesRead === 0) break
        offset += read.bytesRead
      }
      return new TextDecoder().decode(content.subarray(0, offset))
    } finally {
      await handle.close()
    }
  })
}

function diff(path: string, oldText: string | null, newText: string) {
  return { type: "diff" as const, path, oldText, newText }
}

function permissionTitle(
  toolName: string,
  input: ToolInput,
  metadata: ToolInput | undefined,
  previews: ReadonlyArray<Preview>,
  cwd: string,
) {
  // A skipped preview still counts: a patch touching two files is a two-file ask even when one has no preview.
  const hunks = canonicalName(toolName) === "patch" ? patchHunks(input) : []
  const listed = Option.getOrElse(decodeFiles(metadata?.files), () => [])
  const files = Math.max(previews.length, hunks.length, listed.length)
  if (files > 1) return `${files} files`
  switch (canonicalName(toolName)) {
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
    case "patch": {
      const hunk = hunks[0]
      const fallback = hunk ? absolutePath(hunk.type === "update" ? (hunk.movePath ?? hunk.path) : hunk.path, cwd) : undefined
      return filePath(input) ?? previews[0]?.path ?? fallback
    }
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
