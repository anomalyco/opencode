export * as Ripgrep from "./ripgrep.js"

import { Context, Effect, Fiber, Layer, Schema, Stream } from "effect"
import { ChildProcess } from "effect/process"
import { Entry, Match } from "@opencode/schema/filesystem"
import { CrossSpawnSpawner } from "@opencode/util/cross-spawn-spawner"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { collectStream, waitForAbort } from "@opencode/util/process"
import { TextBoundary } from "@opencode/util/text-boundary"
import type { Environment } from "./environment/index.js"
import { NonNegativeInt, PositiveInt, RelativePath } from "./schema.js"
import { RipgrepBinary } from "./ripgrep/binary.js"

/**
 * Small core-owned ripgrep execution adapter. It deliberately exposes raw
 * process-oriented rows, not model text or permission behavior. Search maps
 * these rows into filesystem results; leaf tools own
 * presentation and permission prompts.
 */

const ERROR_BYTES = 8 * 1024
export const MAX_SUBMATCHES = 100
export const MAX_LINE_CHARS = 2_000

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

const rawText = (data: typeof RawData.Type) =>
  "text" in data ? data.text : Buffer.from(data.bytes, "base64").toString("utf8")

// A long line shows the part around its first match, not its start, which may be far from the match.
const around = (text: string, at: number) => {
  const start = Math.max(0, Math.min(at - MAX_LINE_CHARS / 2, text.length - MAX_LINE_CHARS))
  const rest = TextBoundary.tail(text, text.length - start)
  return (
    (start > 0 ? "..." : "") + TextBoundary.head(rest, MAX_LINE_CHARS) + (rest.length > MAX_LINE_CHARS ? "..." : "")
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

export class InvalidGlobError extends globalThis.Error {}

export class InvalidPatternError extends Schema.TaggedError<InvalidPatternError>()("Ripgrep.InvalidPatternError", {
  pattern: Schema.String,
  message: Schema.String,
}) {}

/** The searched directory or file itself could not be read, so an empty result would not mean "no matches". */
export class UnreadableError extends Schema.TaggedError<UnreadableError>()("Ripgrep.UnreadableError", {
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
  readonly find: (input: FindInput) => Effect.Effect<readonly Entry[], Error | InvalidGlobError>
  readonly glob: (input: GlobInput) => Effect.Effect<readonly Entry[], Error | InvalidGlobError | UnreadableError>
  readonly grep: (
    input: GrepInput,
  ) => Effect.Effect<readonly Match[], Error | InvalidGlobError | InvalidPatternError | UnreadableError>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/Ripgrep") {}

const failure = (message: string, cause?: unknown) => new Error({ message, cause })

const normalizePath = (value: string, environment: Environment.Interface) => {
  const path = environment.path.sep === "\\" ? value.replaceAll("\\", "/") : value
  return path.replace(/^(?:\.\/)+/u, "").replace(/^\/+/u, "")
}

// rg uses gitignore glob rules, so a leading "./" never matches and stripping it to "" would drop root anchoring
// (or turn "./!foo" into a negation and "./#foo" into a comment). Rewrite it to "/" instead, leaving a bare "./"
// untouched because rg ignores a lone "/".
const relativeGlob = (pattern: string) => {
  const negated = pattern.startsWith("!")
  const body = negated ? pattern.slice(1) : pattern
  const stripped = body.replace(/^(?:\.\/+)+/u, "")
  if (stripped === body || stripped.trim() === "") return pattern
  return `${negated ? "!" : ""}/${stripped}`
}

// ripgrep also rejects patterns that parse but cannot be built: a literal newline outside multiline mode, or a
// regex that compiles past its size limit. All of them exit 2 before searching anything.
const isInvalidPattern = (stderr: string) =>
  stderr.includes("regex parse error") ||
  stderr.includes("error parsing regex") ||
  stderr.includes("is not allowed in a regex") ||
  stderr.includes("exceeds size limit")

// rg reports a path it cannot read as `rg: <path>: <reason> (os error <code>)`; rg 13 omits the program name.
const unreadableReason = (stderr: string, target: string) =>
  stderr
    .split(/\r?\n/u)
    .map((line) => line.replace(/^rg: /u, ""))
    .find((line) => line.startsWith(`${target}: `) && /\(os error \d+\)$/u.test(line))
    ?.slice(target.length + 2)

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
      readonly parse: (line: string) => Effect.Effect<A | undefined, Error>
      readonly pattern?: string
      /** The path given to rg. When set, failing to read it is an error instead of an empty result. */
      readonly target?: string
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
          const spawn = input.environment.spawner.spawn(
            ChildProcess.make(command, input.args, { cwd: input.cwd, extendEnv: true, stdin: "ignore" }),
          )
          // These --no-config searches don't run preprocessors or decompressors.
          const leaf = input.environment.local && input.environment.path.basename(command).toLowerCase() === "rg.exe"
          const handle = yield* leaf ? Effect.provideService(spawn, CrossSpawnSpawner.WindowsLeaf, true) : spawn
          const stderrFiber = yield* collectStream(handle.stderr, ERROR_BYTES).pipe(
            Effect.map((output) => output.buffer.toString("utf8")),
            Effect.forkScoped,
          )
          let observed = 0
          const rows = yield* Stream.decodeText(handle.stdout).pipe(
            Stream.splitLines,
            Stream.filter((line) => line.length > 0),
            Stream.mapEffect(input.parse),
            Stream.filter((row): row is A => row !== undefined),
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
            if (prefix) return yield* Effect.fail(new InvalidGlobError(stderr.slice(prefix[0].length).trimEnd()))
          }
          if (input.pattern && code === 2 && isInvalidPattern(stderr)) {
            return yield* new InvalidPatternError({ pattern: input.pattern, message: stderr.trim() })
          }
          // Exit code 2 also covers unreadable paths below the target, which only leave the results partial.
          if (input.target && code === 2 && rows.length === 0) {
            const reason = unreadableReason(stderr, input.target)
            if (reason) return yield* new UnreadableError({ message: reason })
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
          cause instanceof Error ||
          cause instanceof InvalidGlobError ||
          cause instanceof InvalidPatternError ||
          cause instanceof UnreadableError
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
          target: ".",
          limit: input.limit,
          signal: input.signal,
          args: [
            "--no-config",
            "--files",
            ...(input.hidden ? ["--hidden"] : []),
            ...(input.follow ? ["--follow"] : []),
            `--glob=${relativeGlob(input.pattern)}`,
            // Positive globs override rg's hidden-file filter; exclude before applying the result limit.
            ...(input.hidden ? [] : ["--glob=!**/.*"]),
            "--glob=!**/.git/**",
            ".",
          ],
          parse: (line) => Effect.succeed(normalizePath(line, input.environment)),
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
            ...(input.pattern === "*" ? [] : [`--glob=${relativeGlob(input.pattern)}`]),
            ...(input.exclude ?? []).map((pattern) => `--glob=${relativeGlob(`!${pattern}`)}`),
            "--glob=!**/.git/**",
            ".",
          ],
          parse: (line) => {
            const relative = normalizePath(line, input.environment)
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
          target: input.file ?? ".",
          args: [
            "--no-config",
            "--json",
            "--hidden",
            "--no-ignore-messages",
            ...(input.literal ? ["--fixed-strings"] : []),
            ...(input.caseSensitive === false ? ["--ignore-case"] : []),
            ...(input.include ? [`--glob=${relativeGlob(input.include)}`] : []),
            "--glob=!**/.git/**",
            "--",
            input.pattern,
            input.file ?? ".",
          ],
          parse: (line) =>
            decodeJsonRecord(line).pipe(
              Effect.mapError((cause) => failure("Invalid ripgrep JSON output", cause)),
              Effect.flatMap((json) => {
                if (!json || typeof json !== "object" || !("type" in json) || json.type !== "match")
                  return Effect.undefined
                return Schema.decodeUnknownEffect(RawMatch)(json).pipe(
                  Effect.map((match) => ({
                    ...match.data,
                    lines: { text: preview(match.data.lines, match.data.submatches[0]?.start) },
                    path: { text: normalizePath(rawText(match.data.path), input.environment) },
                    submatches: match.data.submatches.slice(0, MAX_SUBMATCHES).map((submatch) => ({
                      ...submatch,
                      match: { text: rawText(submatch.match) },
                    })),
                  })),
                  Effect.mapError((cause) => failure("Invalid ripgrep match output", cause)),
                )
              }),
            ),
        }).pipe(
          Effect.map((result) =>
            result.map((match) =>
              Match.make({
                entry: Entry.make({
                  path: RelativePath.make(match.path.text),
                  type: "file",
                }),
                line: match.line_number,
                offset: match.absolute_offset,
                text: match.lines.text,
                submatches: match.submatches.map((submatch) => ({
                  text: submatch.match.text,
                  start: submatch.start,
                  end: submatch.end,
                })),
              }),
            ),
          ),
        ),
    })
  }),
)

export const node = makeLocationNode({ service: Service, layer, deps: [RipgrepBinary.node] })
