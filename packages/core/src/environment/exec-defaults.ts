import { collectStream } from "@opencode/util/process"
import { CrossSpawnSpawner } from "@opencode/util/cross-spawn-spawner"
import { Effect, Fiber, Option, PlatformError, Result, Stream } from "effect"
import path from "node:path"
import { ChildProcess } from "effect/process"
import type { ChildProcessSpawner } from "effect/process/ChildProcessSpawner"
import { ToolOutput } from "../tool-output.js"
import type { Driver } from "./driver.js"
import { Failed, type FileInfo, type Files, type FilesImpl, type FileType, NotFound, WrongKind } from "./files.js"

/**
 * Files derived from spawning processes: one process per intent, "$1" is
 * always the target path. Scripts report classification through an exit-code
 * protocol (44/45/46) so failures never require parsing localized error text;
 * LC_ALL=C pins the one stderr match that remains. Requires GNU coreutils and
 * findutils in the target image — BSD and busybox userlands will not work.
 * Malformed output from these scripts is our own bug and dies as a defect.
 */

/**
 * The most one command's output file keeps. Nothing removes the file until it is a week old, so a runaway command
 * would otherwise fill the disk. Past it the command keeps running and only the file stops growing.
 */
export const MAX_OUTPUT_FILE_BYTES = 128 * 1024 * 1024
const MAX_DATA_BYTES = 64 * 1024 * 1024
const MAX_ERROR_BYTES = 64 * 1024
const NOT_FOUND = 44
const WRONG_KIND = 45
const FAILED = 46
const TAB = "\t"
const utf8 = new TextDecoder()

const loadMetadata = (flags = "") => `
metadata=$(stat ${flags} -c '%F${TAB}%s${TAB}%Y' -- "$1" 2>&1) || {
  case "$metadata" in
    *'No such file or directory'*|*'Not a directory'*) exit ${NOT_FOUND} ;;
    *) printf '%s' "$metadata" >&2; exit ${FAILED} ;;
  esac
}
`

const statScript = `
${loadMetadata()}
printf '%s\n' "$metadata"
`

const readScript = `
${loadMetadata("-L")}
kind=\${metadata%%${TAB}*}
if [ "$kind" != 'regular file' ] && [ "$kind" != 'regular empty file' ]; then
  printf '%s' "$kind" >&2
  exit ${WRONG_KIND}
fi
printf '%s\n' "$metadata"
if [ "$2" = range ]; then
  dd if="$1" iflag=skip_bytes,count_bytes skip="$3" count="$4" status=none
else
  cat -- "$1"
fi
`

const listScript = `
${loadMetadata("-L")}
kind=\${metadata%%${TAB}*}
if [ "$kind" != directory ]; then
  printf '%s' "$kind" >&2
  exit ${WRONG_KIND}
fi
find -H "$1" -mindepth 1 -maxdepth 1 -printf '%y\\0%f\\0'
`

const moveScript = `
${loadMetadata()}
mv -- "$1" "$2"
`

interface Result {
  readonly exitCode: number
  readonly stdout: Uint8Array
  readonly stderr: Uint8Array
}

export const execDefaults = (spawner: ChildProcessSpawner["Service"]): FilesImpl => {
  const run = (
    path: string,
    script: string,
    args: ReadonlyArray<string> = [],
    stdin?: Uint8Array,
  ): Effect.Effect<Result, Failed> =>
    Effect.scoped(
      Effect.gen(function* () {
        const command = ChildProcess.make("sh", ["-c", script, "sh", path, ...args], {
          env: { LC_ALL: "C" },
          extendEnv: true,
          stdin: stdin === undefined ? undefined : Stream.make(stdin),
        })
        const handle = yield* spawner.spawn(command).pipe(Effect.mapError((cause) => new Failed({ path, cause })))
        const [stdout, stderr, exitCode] = yield* Effect.all(
          [
            collectStream(handle.stdout, MAX_DATA_BYTES),
            collectStream(handle.stderr, MAX_ERROR_BYTES),
            handle.exitCode,
          ],
          { concurrency: "unbounded" },
        ).pipe(Effect.mapError((cause) => new Failed({ path, cause })))
        if (stdout.truncated || stderr.truncated) {
          return yield* new Failed({ path, cause: new Error("Process output exceeded its collection limit") })
        }
        return { exitCode, stdout: stdout.buffer, stderr: stderr.buffer }
      }),
    )

  return {
    stat: (path) => run(path, statScript).pipe(Effect.flatMap((result) => classifyPlain(path, result, parseInfo))),
    read: (path, range) =>
      run(
        path,
        readScript,
        range === undefined ? ["whole"] : ["range", String(range.offset), String(range.length)],
      ).pipe(
        Effect.flatMap((result) =>
          classify(path, result, (stdout) => {
            const newline = stdout.indexOf(10)
            if (newline < 0) throw new Error("Missing read metadata header")
            return {
              info: parseInfo(stdout.slice(0, newline)),
              bytes: stdout.slice(newline + 1),
            }
          }),
        ),
      ),
    write: (path, bytes) =>
      run(path, `mkdir -p -- "$(dirname -- "$1")" && cat > "$1"`, [], bytes).pipe(
        Effect.flatMap((result) => complete(path, result)),
      ),
    list: (path) => run(path, listScript).pipe(Effect.flatMap((result) => classify(path, result, parseList))),
    remove: (path) => run(path, `rm -rf -- "$1"`).pipe(Effect.flatMap((result) => complete(path, result))),
    move: (from, to) =>
      run(from, moveScript, [to]).pipe(Effect.flatMap((result) => classifyPlain(from, result, () => undefined))),
    mkdir: (path) => run(path, `mkdir -p -- "$1"`).pipe(Effect.flatMap((result) => complete(path, result))),
    append: (path, bytes) =>
      run(path, `cat >> "$1"`, [], bytes).pipe(Effect.flatMap((result) => complete(path, result))),
  }
}

// Runs the command with fd 1 and fd 2 both on a pipe that a background copier reads, so the output file grows without
// any output frames crossing the link. The copier writes the first `$limit` bytes to the file as they come (unbuffered
// through GNU `stdbuf` where it exists) and keeps reading the rest, so the command keeps running. Past the limit it
// writes the output in 1 MiB segment files beside it, named for the offset they start at: it keeps the first, which
// says the output passed the limit, and the last two, which the process's `tail` reads the output's end from. Only a
// failed mkdir, redirection or file write reaches the dedicated stderr pipe, which the copier holds until it has read
// everything.
const spawnToFileScript = `
out=$1
limit=$2
shift 2
(umask 077 && command -p mkdir -p -- "$(command -p dirname -- "$out")") || exit 1
mask=$(umask); umask 077; set -C
exec 3>"$out" || exit 1
command -p mkfifo -- "$out.pipe" || exit 1
set +C
(
  copy="command -p head -c"
  head=$(command -p -v head) && command -p stdbuf -o0 "$head" -c 0 </dev/null 2>/dev/null &&
    copy="command -p stdbuf -o0 $head -c"
  $copy "$limit" >&3
  exec 3>&-
  at=$limit
  while $copy 1048576 >"$out.tail-$at.out" && [ -s "$out.tail-$at.out" ]; do
    [ "$((at - 2097152))" -gt "$limit" ] && command -p rm -f -- "$out.tail-$((at - 2097152)).out"
    at=$((at + 1048576))
  done
  command -p rm -f -- "$out.tail-$at.out"
  command -p cat >/dev/null
) <"$out.pipe" &
umask "$mask"
exec 3>&- 4>"$out.pipe"
command -p rm -f -- "$out.pipe"
exec "$@" >&4 2>&4 4>&-
`

// How long the copier is still awaited after the command exits; a descendant can keep its pipe open.
const DRAIN_AFTER_EXIT = "1 second"

/**
 * The `spawnToFile` every driver falls back to: the target's own `sh` writes the merged output straight to the file.
 * `paths` is the target's path rules, which say whether its process starts detached, and `files` its files, which
 * the output's end past the file's limit is read from.
 */
export const execSpawnToFile =
  (
    spawner: ChildProcessSpawner["Service"],
    paths: path.PlatformPath,
    options: { readonly files?: FilesImpl; readonly limit?: number } = {},
  ): NonNullable<Driver["spawnToFile"]> =>
  (input) =>
    Effect.gen(function* () {
      const files = options.files ?? execDefaults(spawner)
      // The wrapper hands the command to `exec`, which reads a name starting with "-" as an option, so it never runs.
      if (input.command.startsWith("-"))
        return yield* PlatformError.badArgument({
          module: "Environment",
          method: "spawnToFile",
          description: `${JSON.stringify(input.command)} is not a command: it starts with "-"`,
        })
      const handle = yield* spawner.spawn(
        ChildProcess.make(
          "sh",
          [
            "-c",
            spawnToFileScript,
            "sh",
            input.outputFile,
            String(options.limit ?? MAX_OUTPUT_FILE_BYTES),
            input.command,
            ...input.args,
          ],
          {
            cwd: input.cwd,
            env: input.env,
            extendEnv: true,
            stdin: "ignore",
            stdout: "ignore",
            detached: paths.sep !== "\\",
            forceKillAfter: input.forceKillAfter,
          },
        ),
      )
      return {
        pid: handle.pid,
        exit: Effect.gen(function* () {
          const stderr = yield* collectStream(handle.stderr, MAX_ERROR_BYTES).pipe(
            Effect.map((collected) => utf8.decode(collected.buffer).trim()),
            Effect.orElseSucceed(() => ""),
            Effect.forkChild({ startImmediately: true }),
          )
          const exitResult = yield* Effect.result(handle.exitCode)
          const killed =
            Result.isFailure(exitResult) && exitResult.failure.cause instanceof CrossSpawnSpawner.KilledBySignal
              ? exitResult.failure.cause
              : undefined
          if (Result.isFailure(exitResult) && !killed) return yield* exitResult.failure
          // The copier is done once it closes stderr, so the files hold all the output; a descendant still holding the
          // pipe only delays this by the drain.
          const outputError = yield* Fiber.join(stderr).pipe(
            Effect.timeoutOption(DRAIN_AFTER_EXIT),
            Effect.map(Option.getOrElse(() => "")),
          )
          return {
            ...(killed
              ? { code: null, signal: killed.signal }
              : { code: Result.isSuccess(exitResult) ? exitResult.success : null }),
            ...(outputError ? { outputError } : {}),
          }
        }),
        kill: handle.kill,
        tail: {
          read: (fileSize) => readSegments(files, paths, input.outputFile, fileSize),
          remove: listSegments(files, paths, input.outputFile).pipe(
            Effect.flatMap((segments) =>
              Effect.forEach(segments, (segment) => files.remove(segment.path).pipe(Effect.ignore)),
            ),
            Effect.ignore,
          ),
        },
      }
    })

// The output's end past the file's limit, from the wrapper's segment files. The first starts where the file stopped, so
// output that never reached the limit costs one `stat`.
const readSegments = (files: FilesImpl, paths: path.PlatformPath, outputFile: string, fileSize: number) =>
  Effect.gen(function* () {
    const first = yield* files.stat(`${outputFile}.tail-${fileSize}.out`).pipe(Effect.option)
    if (Option.isNone(first)) return undefined
    const [latest, previous] = yield* listSegments(files, paths, outputFile)
    if (!latest) return undefined
    const read = (segment: string, keep: number) =>
      Effect.gen(function* () {
        const size = (yield* files.stat(segment)).size
        const start = Math.max(0, size - keep)
        return { size, bytes: (yield* files.read(segment, { offset: start, length: size - start })).bytes }
      })
    const last = yield* read(latest.path, ToolOutput.MAX_BYTES)
    const before =
      previous && last.bytes.length < ToolOutput.MAX_BYTES
        ? (yield* read(previous.path, ToolOutput.MAX_BYTES - last.bytes.length)).bytes
        : new Uint8Array(0)
    return { size: latest.at + last.size, bytes: Buffer.concat([before, last.bytes]) }
  }).pipe(Effect.orElseSucceed(() => undefined))

// Newest first.
const listSegments = (files: FilesImpl, paths: path.PlatformPath, outputFile: string) => {
  const directory = paths.dirname(outputFile)
  const prefix = `${paths.basename(outputFile)}.tail-`
  return files.list(directory).pipe(
    Effect.map((entries) =>
      entries
        .flatMap((entry) => {
          if (entry.type !== "file" || !entry.name.startsWith(prefix) || !entry.name.endsWith(".out")) return []
          const at = Number(entry.name.slice(prefix.length, -".out".length))
          return Number.isSafeInteger(at) ? [{ at, path: paths.join(directory, entry.name) }] : []
        })
        .toSorted((a, b) => b.at - a.at),
    ),
  )
}

/** `classify` for scripts whose protocol never reports WrongKind. */
const classifyPlain = <A>(
  path: string,
  result: Result,
  success: (stdout: Uint8Array) => A,
): Effect.Effect<A, NotFound | Failed> => {
  if (result.exitCode === 0) return Effect.sync(() => success(result.stdout))
  if (result.exitCode === NOT_FOUND) return Effect.fail(new NotFound({ path }))
  return Effect.fail(processFailure(path, result))
}

const classify = <A>(
  path: string,
  result: Result,
  success: (stdout: Uint8Array) => A,
): Effect.Effect<A, NotFound | WrongKind | Failed> =>
  result.exitCode === WRONG_KIND
    ? Effect.fail(new WrongKind({ path, actual: parseType(utf8.decode(result.stderr)) }))
    : classifyPlain(path, result, success)

const complete = (path: string, result: Result) =>
  result.exitCode === 0 ? Effect.void : Effect.fail(processFailure(path, result))

const processFailure = (path: string, result: Result) =>
  new Failed({
    path,
    cause: new Error(utf8.decode(result.stderr).trim() || `Process exited with code ${result.exitCode}`),
  })

const parseInfo = (bytes: Uint8Array): FileInfo => {
  const [rawType, rawSize, rawMtime] = utf8.decode(bytes).trim().split(TAB)
  const size = Number(rawSize)
  const mtimeMs = Number(rawMtime) * 1_000
  if (!rawType || !Number.isFinite(size) || !Number.isFinite(mtimeMs)) throw new Error("Invalid stat output")
  return { type: parseType(rawType), size, mtimeMs }
}

const parseType = (value: string): FileType => {
  if (value === "regular file" || value === "regular empty file" || value === "f") return "file"
  if (value === "directory" || value === "d") return "directory"
  if (value === "symbolic link" || value === "l") return "symlink"
  return "other"
}

const parseList = (bytes: Uint8Array) => {
  const fields = utf8.decode(bytes).split("\0")
  fields.pop()
  if (fields.length % 2 !== 0) throw new Error("Invalid find output")
  return Array.from({ length: fields.length / 2 }, (_, index) => ({
    name: fields[index * 2 + 1],
    type: parseType(fields[index * 2]),
  }))
}

/** Drivers with a native channel for every operation skip building the process-backed fallbacks. */
export const makeFiles = (driver: Driver): Files =>
  isComplete(driver.overrides) ? driver.overrides : { ...execDefaults(driver.spawner), ...driver.overrides }

const methods = Object.values({
  read: "read",
  write: "write",
  stat: "stat",
  list: "list",
  remove: "remove",
  move: "move",
  mkdir: "mkdir",
  append: "append",
} satisfies { readonly [Method in keyof FilesImpl]: Method })

const isComplete = (overrides: Partial<Files> | undefined): overrides is Files =>
  overrides !== undefined && methods.every((method) => overrides[method] !== undefined)
