export * as Ripgrep from "./ripgrep.js"

import { Context, Effect, Fiber, Layer, Option, Schema, Stream } from "effect"
import { ChildProcess } from "effect/process"
import { Entry, Match } from "@opencode/schema/filesystem"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { collectStream, waitForAbort } from "@opencode/util/process"
import { TextBoundary } from "@opencode/util/text-boundary"
import type { Environment } from "./environment/index.js"
import { NonNegativeInt, PositiveInt, RelativePath } from "./schema.js"
import { RipgrepBinary } from "./ripgrep/binary.js"
import { RipgrepJsonLine } from "./ripgrep/json-line.js"

/**
 * Small core-owned ripgrep execution adapter. It deliberately exposes raw
 * process-oriented rows, not model text or permission behavior. Search maps
 * these rows into filesystem results; leaf tools own
 * presentation and permission prompts.
 */

const ERROR_BYTES = 8 * 1024
export const MAX_SUBMATCHES = 100
export const MAX_LINE_CHARS = 2_000
// Worst-case 3 UTF-8 bytes per UTF-16 code unit for a full preview window on either side, plus alignment slack.
const WINDOW_HALF_BYTES = MAX_LINE_CHARS * 3 + 16

// rg reports data that is not valid UTF-8 as base64 `bytes` instead of `text`.
const RawData = Schema.Union([Schema.Struct({ text: Schema.String }), Schema.Struct({ bytes: Schema.String })])

const RawMatch = Schema.Struct({
  type: Schema.Literal("match"),
  data: Schema.Struct({
    path: RawData,
    lines: RawData,
    line_number: PositiveInt,
    absolute_offset: NonNegativeInt,
    submatches: Schema.Array(
      Schema.Struct({
        match: RawData,
        start: NonNegativeInt,
        end: NonNegativeInt,
      }),
    ),
  }),
})
const decodeJsonRecord = Schema.decodeUnknownEffect(Schema.fromJsonString(Schema.Unknown))
const decodePositiveIntJson = Schema.decodeUnknownEffect(Schema.fromJsonString(PositiveInt))
const decodeNonNegativeIntJson = Schema.decodeUnknownEffect(Schema.fromJsonString(NonNegativeInt))

const rawText = (data: typeof RawData.Type) =>
  "text" in data ? data.text : Buffer.from(data.bytes, "base64").toString("utf8")

// A long line shows the part around its first match, not its start, which may be far from the match.
const around = (text: string, at: number, hasBefore = false, hasAfter = false) => {
  const maxStart = hasAfter ? text.length : Math.max(0, text.length - MAX_LINE_CHARS)
  const start = Math.max(0, Math.min(at - MAX_LINE_CHARS / 2, maxStart))
  const rest = TextBoundary.tail(text, text.length - start)
  return (
    (hasBefore || start > 0 ? "..." : "") +
    TextBoundary.head(rest, MAX_LINE_CHARS) +
    (hasAfter || rest.length > MAX_LINE_CHARS ? "..." : "")
  )
}

// rg reports a match's start as a byte offset into the line, which is also its index when the line is ASCII.
const preview = (data: typeof RawData.Type, match = 0) => {
  if ("text" in data)
    return data.text.length <= MAX_LINE_CHARS
      ? data.text
      : around(
          data.text,
          Buffer.byteLength(data.text) === data.text.length
            ? match
            : new TextEncoder().encodeInto(data.text, new Uint8Array(match)).read,
        )
  const bytes = Buffer.from(data.bytes, "base64")
  const text = bytes.toString("utf8")
  return text.length <= MAX_LINE_CHARS ? text : around(text, bytes.subarray(0, match).toString("utf8").length)
}

export class Error extends Schema.TaggedError<Error>()("Ripgrep.Error", {
  message: Schema.String,
  cause: Schema.optional(Schema.Defect()),
}) {}

export class InvalidGlobError extends Error {}

export class InvalidPatternError extends Schema.TaggedError<InvalidPatternError>()("Ripgrep.InvalidPatternError", {
  pattern: Schema.String,
  message: Schema.String,
}) {}

export interface FindInput {
  readonly environment: Environment.Interface
  readonly cwd: string
  readonly pattern: string
  readonly limit: number
  readonly exclude?: readonly string[]
  readonly hidden?: boolean
  readonly follow?: boolean
  readonly signal?: AbortSignal
  readonly onEntry?: (entry: Entry) => Effect.Effect<void>
}

export interface GlobInput {
  readonly environment: Environment.Interface
  readonly cwd: string
  readonly pattern: string
  readonly limit: number
  readonly hidden?: boolean
  readonly follow?: boolean
  readonly signal?: AbortSignal
}

export interface GrepInput {
  readonly environment: Environment.Interface
  readonly cwd: string
  readonly pattern: string
  readonly file?: string
  readonly include?: string
  readonly literal?: boolean
  readonly caseSensitive?: boolean
  readonly limit: number
  readonly signal?: AbortSignal
}

export interface Interface {
  readonly find: (input: FindInput) => Effect.Effect<readonly Entry[], Error>
  readonly glob: (input: GlobInput) => Effect.Effect<readonly Entry[], Error>
  readonly grep: (input: GrepInput) => Effect.Effect<readonly Match[], Error | InvalidPatternError>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/Ripgrep") {}

const failure = (message: string, cause?: unknown) => new Error({ message, cause })

const normalizePath = (value: string) =>
  value
    .replace(/^(?:\.[\\/])+/u, "")
    .replace(/^[\\/]+/u, "")
    .replaceAll("\\", "/")

const isInvalidPattern = (stderr: string) =>
  stderr.includes("regex parse error") || stderr.includes("error parsing regex")

const bytesMatchAt = (haystack: Uint8Array, offset: number, needle: Uint8Array) => {
  if (offset + needle.byteLength > haystack.byteLength) return false
  for (let i = 0; i < needle.byteLength; i++) {
    if (haystack[offset + i] !== needle[i]) return false
  }
  return true
}

const readPreviewWindow = (input: {
  readonly environment: Environment.Interface
  readonly cwd: string
  readonly rawPath: string
  readonly lineOffset: number
  readonly matchStart: number
  readonly expectedBytes?: Uint8Array
}) =>
  Effect.gen(function* () {
    const matchByte = input.lineOffset + input.matchStart
    const readStart = Math.max(input.lineOffset, matchByte - WINDOW_HALF_BYTES)
    const readLength = matchByte + WINDOW_HALF_BYTES - readStart
    const read = yield* input.environment.files
      .read(input.environment.path.resolve(input.cwd, input.rawPath), { offset: readStart, length: readLength })
      .pipe(Effect.option)
    if (Option.isNone(read)) return undefined

    const bytes = read.value.bytes
    const matchInBuf = matchByte - readStart
    if (matchInBuf < 0 || matchInBuf > bytes.byteLength) return undefined
    // Fall back if the file changed underneath ripgrep or was transcoded (for example a UTF-16 BOM).
    if (matchInBuf > 0 && bytes.lastIndexOf(0x0a, matchInBuf - 1) !== -1) return undefined
    if (input.expectedBytes && !bytesMatchAt(bytes, matchInBuf, input.expectedBytes)) return undefined

    const hasBefore = readStart > input.lineOffset
    let sliceStart = 0
    if (hasBefore) {
      while (sliceStart < 3 && sliceStart < matchInBuf && (bytes[sliceStart]! & 0xc0) === 0x80) sliceStart++
    }
    const nl = bytes.indexOf(0x0a, matchInBuf)
    const sliceEnd = nl === -1 ? bytes.byteLength : nl + 1
    const hasAfter =
      nl === -1 &&
      (read.value.info.size > 0 ? readStart + bytes.byteLength < read.value.info.size : bytes.byteLength === readLength)

    const text = Buffer.from(bytes.buffer, bytes.byteOffset + sliceStart, sliceEnd - sliceStart).toString("utf8")
    if (!hasBefore && !hasAfter && text.length <= MAX_LINE_CHARS) return text
    const at = Buffer.from(bytes.buffer, bytes.byteOffset + sliceStart, matchInBuf - sliceStart).toString("utf8").length
    return around(text, at, hasBefore, hasAfter)
  })

const decodeRawLine = (line: string): Effect.Effect<Match | undefined, Error> =>
  decodeJsonRecord(line).pipe(
    Effect.mapError((cause) => failure("Invalid ripgrep JSON output", cause)),
    Effect.flatMap((json) => {
      if (!json || typeof json !== "object" || !("type" in json) || json.type !== "match") return Effect.undefined
      return Schema.decodeUnknownEffect(RawMatch)(json).pipe(
        Effect.map((match) =>
          Match.make({
            entry: Entry.make({
              path: RelativePath.make(normalizePath(rawText(match.data.path))),
              type: "file",
            }),
            line: match.data.line_number,
            offset: match.data.absolute_offset,
            text: preview(match.data.lines, match.data.submatches[0]?.start),
            submatches: match.data.submatches.slice(0, MAX_SUBMATCHES).map((submatch) => ({
              text: rawText(submatch.match),
              start: submatch.start,
              end: submatch.end,
            })),
          }),
        ),
        Effect.mapError((cause) => failure("Invalid ripgrep match output", cause)),
      )
    }),
  )

const decodeSkimmedMatch = (
  skimmed: RipgrepJsonLine.SkimmedMatch,
  environment: Environment.Interface,
  cwd: string,
): Effect.Effect<Match, Error> =>
  Effect.gen(function* () {
    const pathDecoded = RipgrepJsonLine.decodeCaptured(skimmed.path)
    if (!pathDecoded) return yield* failure("Invalid ripgrep match output")
    const line = yield* decodePositiveIntJson(skimmed.lineNumber).pipe(
      Effect.mapError((cause) => failure("Invalid ripgrep match output", cause)),
    )
    const offset = yield* decodeNonNegativeIntJson(skimmed.absoluteOffset).pipe(
      Effect.mapError((cause) => failure("Invalid ripgrep match output", cause)),
    )

    let firstExpected: Uint8Array | undefined
    const submatches: Array<{
      readonly text: string
      readonly start: typeof NonNegativeInt.Type
      readonly end: typeof NonNegativeInt.Type
    }> = []
    for (let i = 0; i < skimmed.submatches.length; i++) {
      const item = skimmed.submatches[i]!
      const decoded = RipgrepJsonLine.decodeCaptured(item.match)
      if (!decoded) return yield* failure("Invalid ripgrep match output")
      const start = yield* decodeNonNegativeIntJson(item.start).pipe(
        Effect.mapError((cause) => failure("Invalid ripgrep match output", cause)),
      )
      const end = yield* decodeNonNegativeIntJson(item.end).pipe(
        Effect.mapError((cause) => failure("Invalid ripgrep match output", cause)),
      )
      if (i === 0 && !item.match.truncated) {
        firstExpected = decoded.rawBytes ?? Buffer.from(decoded.text, "utf8")
      }
      submatches.push({
        text: item.match.truncated ? TextBoundary.head(decoded.text, MAX_LINE_CHARS) + "..." : decoded.text,
        start,
        end,
      })
    }

    const matchStart = submatches[0]?.start ?? 0
    const text = yield* Effect.gen(function* () {
      if (skimmed.lines.truncated) {
        const windowed = yield* readPreviewWindow({
          environment,
          cwd,
          rawPath: pathDecoded.text,
          lineOffset: offset,
          matchStart,
          expectedBytes: firstExpected,
        })
        if (windowed !== undefined) return windowed
      }
      const fallback = RipgrepJsonLine.decodeCaptured(skimmed.lines)
      if (!fallback) return yield* failure("Invalid ripgrep match output")
      if (skimmed.lines.truncated) return TextBoundary.head(fallback.text, MAX_LINE_CHARS) + "..."
      if (skimmed.lines.kind === "text") return preview({ text: fallback.text }, matchStart)
      return preview(
        {
          bytes: Buffer.from(
            skimmed.lines.bytes.buffer,
            skimmed.lines.bytes.byteOffset,
            skimmed.lines.bytes.byteLength,
          ).toString("utf8"),
        },
        matchStart,
      )
    })

    return Match.make({
      entry: Entry.make({
        path: RelativePath.make(normalizePath(pathDecoded.text)),
        type: "file",
      }),
      line,
      offset,
      text,
      submatches,
    })
  })

const splitJsonLines = <E>(stdout: Stream.Stream<Uint8Array, E>): Stream.Stream<RipgrepJsonLine.JsonLine, E> =>
  Stream.suspend(() => {
    const reader = RipgrepJsonLine.createReader(MAX_SUBMATCHES)
    return stdout.pipe(
      Stream.flatMap((chunk) => Stream.fromArray(reader.push(chunk))),
      Stream.concat(Stream.suspend(() => Stream.fromArray(reader.finish()))),
    )
  })

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const binary = yield* RipgrepBinary.Service

    const run = <A>(input: {
      readonly environment: Environment.Interface
      readonly cwd: string
      readonly args: string[]
      readonly limit: number
      readonly signal?: AbortSignal
      readonly parse?: (line: string) => Effect.Effect<A | undefined, Error>
      readonly read?: <E>(stdout: Stream.Stream<Uint8Array, E>) => Stream.Stream<A, E | Error>
      readonly pattern?: string
      readonly onItem?: (item: A) => Effect.Effect<void>
    }) => {
      const program = Effect.scoped(
        Effect.gen(function* () {
          const command = !input.environment.rg
            ? yield* failure(`Search is not available on ${input.environment.id} yet.`)
            : input.environment.local
              ? yield* binary.filepath
              : yield* input.environment.rg.pipe(
                  Effect.mapError((cause) => failure(`Unable to resolve ripgrep on ${input.environment.id}`, cause)),
                )
          const handle = yield* input.environment.spawner.spawn(
            ChildProcess.make(command, input.args, { cwd: input.cwd, extendEnv: true, stdin: "ignore" }),
          )
          const stderrFiber = yield* collectStream(handle.stderr, ERROR_BYTES).pipe(
            Effect.map((output) => output.buffer.toString("utf8")),
            Effect.forkScoped,
          )
          let observed = 0
          const stream = input.read
            ? input.read(handle.stdout)
            : Stream.decodeText(handle.stdout).pipe(
                Stream.splitLines,
                Stream.filter((line) => line.length > 0),
                Stream.mapEffect(input.parse!),
                Stream.filter((row): row is A => row !== undefined),
              )
          const rows = yield* stream.pipe(
            Stream.tap((row) => {
              if (!input.onItem || observed++ >= input.limit) return Effect.void
              return input.onItem(row)
            }),
            Stream.take(input.limit + 1),
            Stream.runCollect,
          )
          const truncated = rows.length > input.limit
          if (truncated) return rows.slice(0, input.limit)

          const code = yield* handle.exitCode
          const stderr = yield* Fiber.join(stderrFiber)
          if (code === 2) {
            // rg 13 omits the program name. Ignore-file diagnostics start with a path and line number.
            const prefix = /^(?:rg: )?error parsing glob /.exec(stderr)
            if (prefix) return yield* new InvalidGlobError({ message: stderr.slice(prefix[0].length).trimEnd() })
          }
          if (input.pattern && code === 2 && isInvalidPattern(stderr)) {
            return yield* new InvalidPatternError({ pattern: input.pattern, message: stderr.trim() })
          }
          if (code !== 0 && code !== 1 && code !== 2) {
            return yield* failure(stderr.trim() || `ripgrep failed with code ${code}`)
          }
          return code === 1 ? [] : rows
        }),
      )
      const abortable = input.signal ? program.pipe(Effect.raceFirst(waitForAbort(input.signal))) : program
      return abortable.pipe(
        Effect.mapError((cause) =>
          cause instanceof Error || cause instanceof InvalidPatternError
            ? cause
            : failure("ripgrep execution failed", cause),
        ),
      )
    }

    return Service.of({
      glob: (input) =>
        run<string>({
          environment: input.environment,
          cwd: input.cwd,
          limit: input.limit,
          signal: input.signal,
          args: [
            "--no-config",
            "--files",
            ...(input.hidden ? ["--hidden"] : []),
            ...(input.follow ? ["--follow"] : []),
            `--glob=${input.pattern}`,
            // Positive globs override rg's hidden-file filter; exclude before applying the result limit.
            ...(input.hidden ? [] : ["--glob=!**/.*"]),
            "--glob=!**/.git/**",
            ".",
          ],
          parse: (line) => Effect.succeed(normalizePath(line)),
        }).pipe(
          Effect.map((result) =>
            result.map((relative) =>
              Entry.make({
                path: RelativePath.make(relative),
                type: "file",
              }),
            ),
          ),
          Effect.catchTag("Ripgrep.InvalidPatternError", (cause) => Effect.fail(failure(cause.message, cause))),
        ),
      find: (input) =>
        run<Entry>({
          environment: input.environment,
          cwd: input.cwd,
          limit: input.limit,
          signal: input.signal,
          args: [
            "--no-config",
            "--files",
            ...(input.hidden ? ["--hidden"] : []),
            ...(input.follow ? ["--follow"] : []),
            ...(input.pattern === "*" ? [] : [`--glob=${input.pattern}`]),
            ...(input.exclude ?? []).map((pattern) => `--glob=!${pattern}`),
            "--glob=!**/.git/**",
            ".",
          ],
          parse: (line) => {
            const relative = normalizePath(line)
            return Effect.succeed(
              Entry.make({
                path: RelativePath.make(relative),
                type: "file",
              }),
            )
          },
          onItem: input.onEntry,
        }).pipe(Effect.catchTag("Ripgrep.InvalidPatternError", (cause) => Effect.fail(failure(cause.message, cause)))),
      grep: (input) =>
        run({
          ...input,
          args: [
            "--no-config",
            "--json",
            "--hidden",
            "--no-messages",
            ...(input.literal ? ["--fixed-strings"] : []),
            ...(input.caseSensitive === false ? ["--ignore-case"] : []),
            ...(input.include ? [`--glob=${input.include}`] : []),
            "--glob=!**/.git/**",
            "--",
            input.pattern,
            input.file ?? ".",
          ],
          read: (stdout) =>
            splitJsonLines(stdout).pipe(
              Stream.mapEffect((line) => {
                if (line.kind === "invalid") return Effect.fail(failure(line.message))
                if (line.kind === "raw") return decodeRawLine(line.text)
                return decodeSkimmedMatch(line.match, input.environment, input.cwd)
              }),
              Stream.filter((row): row is Match => row !== undefined),
            ),
        }),
    })
  }),
)

export const node = makeLocationNode({ service: Service, layer, deps: [RipgrepBinary.node] })
