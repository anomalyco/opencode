export * as McpStdio from "./stdio.js"

import {
  deserializeMessage,
  isJSONRPCResponse,
  ProtocolErrorCode,
  serializeMessage,
  type JSONRPCMessage,
  type Transport,
} from "@modelcontextprotocol/client"
import { Cause, Duration, Effect, Fiber, Option, Queue, Result, Scope, Stream } from "effect"
import { ChildProcess } from "effect/process"
import type { ChildProcessHandle } from "effect/process/ChildProcessSpawner"
import { Environment } from "../environment/index.js"
import { FileAccess } from "../file-access.js"
import { toError } from "./errors.js"

/** Mirrors StdioClientTransport: wait this long for a graceful exit after stdin closes. */
const CLOSE_GRACE = Duration.seconds(2)

/** Mirrors StdioClientTransport: escalate SIGTERM to SIGKILL after this long. */
const FORCE_KILL_AFTER = Duration.seconds(2)
const OUTGOING_CAPACITY = 64
const MAX_FRAME_BYTES = 16 * 1024 * 1024
// An unexpected exit is reported with its exit code and the end of stderr, which usually names the cause.
const EXIT_WAIT = Duration.seconds(1)
const STDERR_TAIL = 1_000

export interface Options {
  /** Server name; only used to attribute logs. */
  readonly server: string
  readonly command: string
  readonly args: ReadonlyArray<string>
  readonly cwd: string
  /**
   * Environment declared by the server config, and nothing else.
   *
   * The host environment is merged in by the spawner via `extendEnv`, which keeps the merge on the
   * side that actually runs the process: the local driver extends with the host's `process.env`
   * (what the MCP SDK's transport did), while a workspace driver extends with the sandbox's own
   * environment. Host variables therefore never cross the seam into a remote workspace.
   */
  readonly environment: Record<string, string>
}

/**
 * Resolves a local server's configured `cwd` against the workspace directory, expanding `~` to the
 * opencode host's home. Environments do not expose their own home, so a workspace-backed location
 * gets the host's home too.
 */
export const resolveCwd = (directory: string, cwd: string | undefined) =>
  cwd ? FileAccess.resolvePath(directory, cwd) : directory

/**
 * MCP stdio transport that spawns its server through the location's `Environment` instead of the
 * SDK's host-bound `StdioClientTransport`, so a workspace-backed location runs its MCP servers
 * wherever the rest of its execution happens.
 *
 * The process is acquired in the calling scope: closing the scope kills it (the spawner kills the
 * whole process group, so descendants go too) regardless of whether the transport was closed.
 */
export const make = Effect.fnUntraced(function* (options: Options) {
  const environment = yield* Environment.Service
  const scope = yield* Effect.scope
  // SDK transport methods run outside any fiber; keep the caller's logger, log level, and clock.
  const runPromise = Effect.runPromiseWith(yield* Effect.context())
  // Outgoing frames are queued rather than written to `handle.stdin` directly: the sink closes the
  // stream it is run with, and stdin must stay open across the whole session.
  const outgoing = yield* Queue.bounded<string, Cause.Done>(OUTGOING_CAPACITY)
  const state: { phase: "ready" | "starting" | "open" | "closed"; handle?: ChildProcessHandle } = { phase: "ready" }
  let closing: Promise<void> | undefined
  // Bytes of the unterminated line, kept as chunk views and joined once its newline arrives.
  let pending: Array<Uint8Array> = []
  let pendingBytes = 0
  const decoder = new TextDecoder()
  let stderr = ""

  const stop = Effect.fnUntraced(function* (handle: ChildProcessHandle) {
    // Exit completion can precede descendant cleanup after the capture deadline.
    yield* Effect.timeoutOption(handle.exitCode, CLOSE_GRACE).pipe(Effect.ignore)
    yield* handle.kill({ killSignal: "SIGTERM", forceKillAfter: FORCE_KILL_AFTER })
  }, Effect.ignore())

  const close = () =>
    (closing ??= runPromise(
      Effect.gen(function* () {
        state.phase = "closed"
        pending = []
        pendingBytes = 0
        Queue.endUnsafe(outgoing)
        // A spawn still in flight is not awaited, since a stuck spawner would hang close forever; start
        // stops the process itself if the spawn finishes after this.
        const handle = state.handle
        if (!handle) return
        state.handle = undefined
        yield* stop(handle)
      }).pipe(Effect.ensuring(Queue.shutdown(outgoing))),
    ))

  // `pid` and `stderr` match the SDK's StdioClientTransport accessors. The SDK detects stdio by their
  // presence, and only for stdio does it treat an unanswered server/discover probe as a legacy server.
  // stderr is drained into the debug log, so no stream is handed out.
  const transport: Transport & { readonly pid: number | null; readonly stderr: null } = {
    get pid() {
      return state.handle?.pid ?? null
    },
    stderr: null,
    start: () => {
      if (state.phase !== "ready") return Promise.reject(new Error("Stdio transport already started"))
      state.phase = "starting"
      return runPromise(
        Effect.gen(function* () {
          const handle = yield* environment.spawner.spawn(
            ChildProcess.make(options.command, [...options.args], {
              cwd: options.cwd,
              env: options.environment,
              extendEnv: true,
              stdin: { stream: Stream.encodeText(Stream.fromQueue(outgoing)), endOnDone: true },
              stdout: "pipe",
              stderr: "pipe",
              forceKillAfter: FORCE_KILL_AFTER,
            }),
          )
          state.handle = handle
          if (state.phase === "closed") {
            state.handle = undefined
            return yield* stop(handle)
          }
          state.phase = "open"
          yield* startOutput(handle)
        }).pipe(Scope.provide(scope)),
      )
    },
    send: (message: JSONRPCMessage) =>
      state.phase !== "open"
        ? Promise.reject(new Error("Not connected"))
        : runPromise(
            Queue.offer(outgoing, serializeMessage(message)).pipe(
              Effect.flatMap((offered) => (offered ? Effect.void : Effect.fail(new Error("Not connected")))),
            ),
          ),
    close,
  }

  const deliver = (chunk: Uint8Array) => {
    let start = 0
    let newline = chunk.indexOf(10)
    while (newline !== -1 && state.phase !== "closed") {
      const line = chunk.subarray(start, newline)
      const size = pendingBytes + line.length
      if (size > MAX_FRAME_BYTES) return oversized()
      receive(pending.length === 0 ? line : Buffer.concat([...pending, line], size))
      pending = []
      pendingBytes = 0
      start = newline + 1
      newline = chunk.indexOf(10, start)
    }
    if (start === chunk.length || state.phase === "closed") return
    pendingBytes += chunk.length - start
    if (pendingBytes > MAX_FRAME_BYTES) return oversized()
    // A view is enough: the runtime hands out a fresh buffer for every pipe read.
    pending.push(start === 0 ? chunk : chunk.subarray(start))
  }

  const receive = (line: Uint8Array) => {
    const text = decoder.decode(line.at(-1) === 13 ? line.subarray(0, -1) : line)
    if (text.trim() === "") return
    const message = Result.try({
      try: () => deserializeMessage(text),
      catch: (cause) => new Error(`Invalid MCP stdio message from ${options.server}: ${cause}`, { cause }),
    })
    if (Result.isSuccess(message)) return transport.onmessage?.(message.success)
    transport.onerror?.(message.failure)
    if (state.phase === "closed") return
    // The server has answered, so a request this line replies to must settle now instead of timing out.
    const reply = salvageReply(text, message.failure.cause)
    if (reply) transport.onmessage?.(reply)
  }

  // Closing fails every pending request at once rather than leaving the one this line answered waiting.
  const oversized = () => {
    transport.onerror?.(
      new Error(`MCP server ${options.server} wrote more than 16 MiB to stdout without a message boundary`),
    )
    void close()
  }

  const startOutput = (handle: ChildProcessHandle) =>
    Effect.gen(function* () {
      // Drain stderr into the debug log so chatty servers cannot stall on a full pipe.
      const drain = yield* Effect.forkScoped(
        handle.stderr.pipe(
          Stream.decodeText(),
          Stream.tap((output) => Effect.sync(() => (stderr = (stderr + output).slice(-STDERR_TAIL)))),
          Stream.runForEach((output) =>
            output.trim() === ""
              ? Effect.void
              : Effect.logDebug("mcp server stderr", { server: options.server, output }),
          ),
          Effect.ignore,
        ),
      )

      yield* Effect.forkScoped(
        Stream.runForEach(handle.stdout, (chunk) => Effect.sync(() => deliver(chunk))).pipe(
          Effect.tapCause((cause) =>
            Effect.sync(() => {
              const error = Cause.squash(cause)
              transport.onerror?.(toError(error))
            }),
          ),
          Effect.ignore,
          // stdout ending means the server is gone.
          Effect.ensuring(
            Effect.gen(function* () {
              const unexpected = state.phase !== "closed"
              if (unexpected) {
                // stdout can end before the final stderr output has been read.
                const code = yield* Fiber.await(drain).pipe(
                  Effect.andThen(handle.exitCode),
                  Effect.timeoutOption(EXIT_WAIT),
                  Effect.orElseSucceed(() => Option.none()),
                )
                const exited = Option.match(code, {
                  onNone: () => "MCP server process exited",
                  onSome: (code) => `MCP server process exited with code ${code}`,
                })
                const output = stderr.trim()
                transport.onerror?.(new Error(output ? `${exited}: ${output}` : exited))
                yield* Effect.promise(close)
              }
              transport.onclose?.()
            }),
          ),
        ),
      )
    })

  return transport
})

const isSpace = (char: string) => char === " " || char === "\t" || char === "\n" || char === "\r"
const isDelimiter = (char: string) =>
  isSpace(char) ||
  char === '"' ||
  char === "{" ||
  char === "}" ||
  char === "[" ||
  char === "]" ||
  char === ":" ||
  char === ","

/**
 * The reply carried by a line that isn't a valid message: the reply itself when other output precedes it, or an error
 * for the request a malformed reply answers. The client logs and drops replies to requests that are not pending.
 */
function salvageReply(text: string, cause: unknown): JSONRPCMessage | undefined {
  const first = text.search(/\S/)
  const pattern = /\{\s*"/g
  for (let match = pattern.exec(text); match; match = pattern.exec(text)) {
    const start = match.index
    const rest = text.slice(start)
    if (start > 0) {
      // Only a complete reply counts here when stray output precedes it: this may be a log line quoting a message,
      // with the real reply still to come on the same line.
      const message = Result.try(() => deserializeMessage(rest))
      if (Result.isSuccess(message) && isJSONRPCResponse(message.success)) return message.success
      if (start !== first) continue
      // Whitespace before the reply is just a prefix; a malformed reply still answers a request.
    }
    const id = replyID(rest)
    if (id === undefined) continue
    return {
      jsonrpc: "2.0",
      id,
      error: {
        code: ProtocolErrorCode.ParseError,
        message: `MCP server sent an invalid reply${cause instanceof SyntaxError ? `: ${cause.message}` : ""}`,
      },
    }
  }
}

/** Reads the top-level `id` of a malformed JSON-RPC reply; undefined for requests, notifications and other JSON. */
function replyID(text: string) {
  let index = 0
  while (index < text.length && isSpace(text[index]!)) index++
  if (text[index] !== "{") return
  const keys = new Set<string>()
  let jsonrpc = ""
  let id: string | number | undefined
  let seenID = false
  let depth = 0
  let key = ""
  let previous = ""
  while (index < text.length) {
    const char = text[index]!
    if (isSpace(char)) {
      index++
      continue
    }
    let end = index + 1
    if (char === '"') {
      while (end < text.length && text[end] !== '"') end += text[end] === "\\" ? 2 : 1
      // An unterminated string: the line was cut short.
      if (end >= text.length) break
      end++
    } else if (char !== "{" && char !== "[" && char !== "}" && char !== "]" && char !== ":" && char !== ",") {
      while (end < text.length && !isDelimiter(text[end]!)) end++
    }
    const token = text.slice(index, end)
    index = end

    if (token === "{" || token === "[") {
      depth++
      previous = token
      continue
    }
    if (token === "}" || token === "]") {
      depth--
      if (depth <= 0) break
      previous = token
      continue
    }
    if (depth !== 1) {
      previous = token
      continue
    }
    if (token === ":") {
      key = previous
      keys.add(key)
    } else if (previous === ":" && key === '"id"' && !seenID) {
      seenID = true
      let after = index
      while (after < text.length && isSpace(text[after]!)) after++
      const terminated = token.startsWith('"') || text[after] === "," || text[after] === "}"
      const value = Result.try(() => JSON.parse(token))
      if (
        terminated &&
        Result.isSuccess(value) &&
        (typeof value.success === "string"
          ? value.success.trim() !== ""
          : typeof value.success === "number" && Number.isSafeInteger(value.success))
      )
        id = value.success
    } else if (previous === ":" && key === '"jsonrpc"') {
      jsonrpc = token
    }
    previous = token
  }
  if (!keys.has('"jsonrpc"') || jsonrpc !== '"2.0"' || keys.has('"method"')) return
  if (!keys.has('"result"') && !keys.has('"error"')) return
  return id
}
