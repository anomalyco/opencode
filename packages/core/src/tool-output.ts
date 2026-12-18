export * as ToolOutput from "./tool-output.js"

import path from "path"
import { isUtf8 } from "node:buffer"
import type { Tool } from "./tool.js"
import { Context, Duration, Effect, Layer, Queue } from "effect"
import { makeGlobalNode, makeLocationNode } from "@opencode/util/effect/app-node"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"
import { Identifier } from "@opencode/schema/identifier"
import { FileRetention } from "./file-retention.js"
import { State } from "./state.js"

export const MAX_LINES = 2_000
export const MAX_BYTES = 50 * 1024 // 50 KiB
export const RETENTION = Duration.days(7)
export const DIRECTORY = "tool-output"

export const fileName = (timestamp?: number) => "tool_" + Identifier.create(false, timestamp)

type Result = Tool.NormalizedResult

export type TruncateOptions = {
  /**
   * The full output when the result's text is already a shortened form of it. It is saved in place of the text, and
   * even when the text fits, so the result's one marker and `outputPath` point to everything.
   */
  readonly full?: string
}

export type Limits = {
  maxLines: number
  maxBytes: number
}

export type Editor = {
  configure: (limits: Partial<Limits>) => void
}

export interface Interface extends State.Transformable<Editor> {
  /** The configured `tool_output` limits a result is cut to. */
  readonly limits: Effect.Effect<Limits>
  readonly truncate: (result: Result, options?: TruncateOptions) => Effect.Effect<Result>
  /** Writes bytes the model cannot receive inline to a retained file and returns its path. */
  readonly save: (bytes: Uint8Array, extension: string) => Effect.Effect<string>
  readonly cleanup: () => Effect.Effect<void>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/ToolOutput") {}

class Cleanup extends Context.Service<Cleanup, { readonly wake: () => void }>()("@opencode/ToolOutputCleanup") {}

const listToolOutputs = (fs: FSUtil.Interface, directory: string) =>
  fs.readDirectory(directory).pipe(
    Effect.map((entries) => entries.filter((entry) => /^tool_[0-9a-f]{12}/.test(entry))),
    Effect.orElseSucceed(() => []),
  )

const cleanup = Effect.fn("ToolOutput.cleanup")(function* (fs: FSUtil.Interface, directory: string) {
  const entries = yield* listToolOutputs(fs, directory)
  if (entries.length === 0) return 0
  yield* FileRetention.cleanup(
    fs,
    entries.map((entry) => path.join(directory, entry)),
    RETENTION,
  )
  return (yield* listToolOutputs(fs, directory)).length
})

// The system error message ("ENOSPC: no space left on device, write") without the stack or wrapper text.
const describe = (error: FSUtil.Error) => {
  const cause = error._tag === "PlatformError" ? error.reason.cause : error.cause
  return cause instanceof Error ? cause.message.split("\n")[0] : error.message
}

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const fs = yield* FSUtil.Service
    const global = yield* Global.Service
    const sweeper = yield* Cleanup
    const directory = path.join(global.data, DIRECTORY)
    const state = State.create<Limits, Editor>({
      name: "tool-output",
      initial: () => ({ maxLines: MAX_LINES, maxBytes: MAX_BYTES }),
      editor: (editor) => ({
        configure: (limits) => {
          if (limits.maxLines !== undefined) editor.maxLines = limits.maxLines
          if (limits.maxBytes !== undefined) editor.maxBytes = limits.maxBytes
        },
      }),
    })

    const write = Effect.fnUntraced(function* (text: string) {
      const file = path.join(directory, fileName())
      const failure = yield* fs.ensureDir(directory).pipe(
        Effect.andThen(fs.writeFileString(file, text)),
        Effect.tap(() => Effect.sync(sweeper.wake)),
        Effect.as(undefined),
        Effect.catch((error) =>
          Effect.logWarning("failed to save full tool output", { file, cause: error }).pipe(Effect.as(describe(error))),
        ),
      )
      return {
        file,
        failure,
        saved: failure === undefined ? `full output saved to ${file}` : `full output could not be saved: ${failure}`,
      }
    })

    const truncate = Effect.fnUntraced(function* (result: Result, options?: TruncateOptions) {
      if (result.metadata?.truncated !== undefined) return result
      const content = result.content
      // A line break joins text parts unless the text before already ends in one.
      const text = content.reduce(
        (joined, item) =>
          item.type !== "text"
            ? joined
            : joined === "" || joined.endsWith("\n")
              ? joined + item.text
              : `${joined}\n${item.text}`,
        "",
      )
      const limits = state.get()
      const totalLines = countLines(text)
      const fits = totalLines <= limits.maxLines && Buffer.byteLength(text, "utf-8") <= limits.maxBytes
      if (fits && options?.full === undefined) return { ...result, metadata: { ...result.metadata, truncated: false } }
      const saved = yield* write(options?.full ?? text)
      const metadata = {
        ...result.metadata,
        truncated: true,
        ...(saved.failure === undefined && { outputPath: saved.file }),
      }
      // A shortened text that fits takes the note on its own line, unless the note would push it over the limits.
      const note = `[${saved.saved}]`
      if (
        fits &&
        totalLines + 1 <= limits.maxLines &&
        Buffer.byteLength(`${text}\n${note}`, "utf-8") <= limits.maxBytes
      )
        return { ...result, content: [...content, { type: "text" as const, text: note }], metadata }

      const bytes = Buffer.from(text, "utf-8")
      const maxLines = fits ? Math.max(0, limits.maxLines - 1) : limits.maxLines
      const maxBytes = fits ? Math.max(0, limits.maxBytes - Buffer.byteLength(`\n${note}`, "utf-8")) : limits.maxBytes
      const ends = keepEnds(bytes, bytes, 0, bytes.length, maxBytes, maxLines)
      if (ends.cut === 0)
        return { ...result, content: [...content, { type: "text" as const, text: note }], metadata }
      const shown = [ends.start.toString("utf-8"), cutNote(ends, totalLines, saved.saved), ends.end.toString("utf-8")]
        .filter((part) => part !== "")
        .map((part) => part.replace(/\r?\n$/, ""))
        .join("\n\n")
      // The text parts become one, where the first was; files keep their places.
      const first = content.findIndex((item) => item.type === "text")
      return {
        ...result,
        content:
          first === -1
            ? [...content, { type: "text" as const, text: shown }]
            : content.flatMap((item, index): Tool.Content[] =>
                item.type !== "text" ? [item] : index === first ? [{ ...item, text: shown }] : [],
              ),
        metadata,
      }
    })

    const save = Effect.fnUntraced(function* (bytes: Uint8Array, extension: string) {
      const file = path.join(directory, fileName() + extension)
      yield* fs.writeWithDirs(file, bytes).pipe(Effect.orDie)
      sweeper.wake()
      return file
    })

    return Service.of({
      transform: state.transform,
      reload: state.reload,
      limits: Effect.sync(() => ({ ...state.get() })),
      truncate,
      save,
      cleanup: () => cleanup(fs, directory).pipe(Effect.asVoid),
    })
  }),
)

const cleanupLayer = Layer.effect(
  Cleanup,
  Effect.gen(function* () {
    const fs = yield* FSUtil.Service
    const global = yield* Global.Service
    const directory = path.join(global.data, DIRECTORY)
    const wake = yield* Queue.sliding<void>(1)
    const sweep = Effect.gen(function* () {
      yield* Queue.clear(wake)
      return yield* cleanup(fs, directory)
    })
    // Run one startup sweep, then only keep the hourly timer armed while retained files exist on disk.
    yield* sweep.pipe(
      Effect.flatMap((remaining) => (remaining === 0 ? Queue.take(wake) : Effect.void)),
      Effect.andThen(Effect.sleep(Duration.hours(1))),
      Effect.forever,
      Effect.forkScoped,
    )
    return Cleanup.of({ wake: () => Queue.offerUnsafe(wake, undefined) })
  }),
)

const cleanupNode = makeGlobalNode({
  service: Cleanup,
  layer: cleanupLayer,
  deps: [FSUtil.node, Global.node],
})

export const node = makeLocationNode({
  service: Service,
  layer,
  deps: [FSUtil.node, Global.node, cleanupNode],
})

/** How many lines `text` has, not counting an empty one after a final line break. Counts without splitting. */
export function countLines(text: string) {
  if (text === "") return 0
  let count = 1
  for (let index = text.indexOf("\n"); index !== -1 && index < text.length - 1; index = text.indexOf("\n", index + 1))
    count++
  return count
}

/** Find a UTF-8 character crossing this byte offset. A valid prefix at a live EOF has no end yet. */
export function splitCharacter(bytes: Buffer, cut: number, running: boolean) {
  for (let start = cut - 1; start >= Math.max(0, cut - 3); start--) {
    const lead = bytes[start]
    if ((lead & 0xc0) === 0x80) continue
    if (lead < 0xc2 || lead > 0xf4) return
    const end = start + (lead < 0xe0 ? 2 : lead < 0xf0 ? 3 : 4)
    if (end <= cut) return
    const char = bytes.subarray(start, end)
    if (end <= bytes.length) return isUtf8(char) ? { start, end } : undefined
    if (running && new TextDecoder().decode(char, { stream: true }) === "") return { start, end: undefined }
    return
  }
}

export function formatSize(bytes: number) {
  const kb = bytes / 1024
  if (kb < 1) return bytes === 1 ? "1 byte" : `${bytes} bytes`
  return kb > 1024 ? `${(kb / 1024).toFixed(1)} MB` : `${Math.round(kb)} KB`
}

/**
 * The start and end of an output too long for the limits, each up to half of both. `head` holds its first bytes and
 * `tail` its last ones from `tailFrom`.
 */
export function keepEnds(
  head: Buffer,
  tail: Buffer,
  tailFrom: number,
  size: number,
  maxBytes: number,
  maxLines: number,
) {
  const headSize = Math.min(size, Math.ceil(maxBytes / 2))
  const tailStart = Math.max(0, size - Math.floor(maxBytes / 2))
  const start = head.subarray(0, startEnd(head, headSize, Math.ceil(maxLines / 2), headSize === size, tailStart))
  const from = endStart(tail, tailStart - tailFrom, Math.floor(maxLines / 2))
  const end = tail.subarray(from)
  // Whether the end starts inside a line, part of which was cut.
  const endCutsLine = end.length > 0 && tailFrom + from > 0 && tail[from - 1] !== 10
  return { start, end, endCutsLine, cut: Math.max(0, size - start.length - end.length) }
}

/**
 * "[lines 1001-2000 of 3000 cut (10 KB); …]", "part of …" when a cut falls inside a line, or only the size when the
 * line count is unknown.
 */
export function cutNote(ends: ReturnType<typeof keepEnds>, total: number | undefined, saved: string) {
  const size = formatSize(ends.cut)
  if (total === undefined) return `[${size} cut; ${saved}]`
  const first = newlinesIn(ends.start) + 1
  const endLines = newlinesIn(ends.end) + (ends.end.length > 0 && ends.end.at(-1) !== 10 ? 1 : 0)
  const last = total - endLines + (ends.endCutsLine ? 1 : 0)
  const partly = (ends.start.length > 0 && ends.start.at(-1) !== 10) || ends.endCutsLine
  const range = first === last ? `line ${first}` : `lines ${first}-${last}`
  return `[${partly ? "part of " : ""}${range} of ${total} cut (${size}); ${saved}]`
}

export function newlinesIn(bytes: Buffer) {
  let count = 0
  for (let index = bytes.indexOf(10); index !== -1; index = bytes.indexOf(10, index + 1)) count++
  return count
}

// Where the kept start of an output ends: after its first `count` lines, within `limit` bytes of `bytes`. A longer start
// ends after a line break, or a whole character when that would drop more than half of it. `tailStart` is where the
// kept end can start, so a line break just past the limit can join the start without overlapping it.
function startEnd(bytes: Buffer, limit: number, count: number, whole: boolean, tailStart: number) {
  const bound = Math.min(limit, bytes.length)
  if (bound <= 0) return 0
  let end = 0
  for (let line = 0; line < count; line++) {
    const next = bytes.indexOf(10, end)
    if (next === -1 || next >= bound) {
      if (whole) return bound
      if (bytes[bound] === 10 && bound + 1 < tailStart) return bound + 1
      const lineEnd = bytes.lastIndexOf(10, bound - 1) + 1
      if (lineEnd > bound / 2) return lineEnd
      if (bytes[bound - 1] === 13 && bytes[bound] === 10) return bound - 1
      return splitCharacter(bytes, bound, false)?.start ?? bound
    }
    end = next + 1
  }
  return end
}

// Where the kept end of an output starts, at `from` or later in `bytes`: before its last `count` lines. A longer end
// starts after a line break, or a whole character when that would drop more than half of it.
function endStart(bytes: Buffer, from: number, count: number) {
  const minFrom = Math.min(Math.max(0, from), bytes.length)
  if (count === 0 || minFrom >= bytes.length) return bytes.length
  let start = bytes.length - (bytes.at(-1) === 10 ? 1 : 0)
  for (let line = 0; line < count; line++) {
    const previous = start > 0 ? bytes.lastIndexOf(10, start - 1) : -1
    if (previous < minFrom - 1) {
      if (minFrom === 0 || bytes[minFrom - 1] === 10) return minFrom
      const lineStart = bytes.indexOf(10, minFrom) + 1
      if (lineStart > 0 && lineStart < bytes.length && lineStart - minFrom < (bytes.length - minFrom) / 2)
        return lineStart
      return splitCharacter(bytes, minFrom, false)?.end ?? minFrom
    }
    start = previous
  }
  return start + 1
}
