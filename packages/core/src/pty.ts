export * as Pty from "./pty.js"

import { makeLocationNode } from "@opencode/util/effect/app-node"
import type { Disp, Proc } from "#pty"
import { Context, Effect, Layer, Schema, Types } from "effect"
import { Pty } from "@opencode/schema/pty"
import { Bus } from "./bus.js"
import { EnvironmentHost } from "./environment/host.js"
import { Environment } from "./environment/index.js"
import { Location } from "./location.js"
import { ShellSelect } from "./shell/select.js"
import { lazy } from "./util/lazy.js"

const BUFFER_LIMIT = 1024 * 1024 * 2
// Cap buffered live output for attachments that have not activated yet so stalled callers cannot leak memory.
const PENDING_LIMIT = BUFFER_LIMIT * 4
const COMPACT_HEAD_THRESHOLD = 1024
// Exited sessions stay observable (status, exit code, retained output) until removed explicitly.
// Cap retention so abandoned terminals do not accumulate unbounded buffers.
const EXITED_LIMIT = 25
const pty = lazy(() => import("#pty"))

type Subscriber = {
  readonly onData: (chunk: string) => void
  readonly onEnd: (event: { exitCode?: number }) => void
  active: boolean
  detached: boolean
  pending: string[]
  pendingLength: number
  end?: { exitCode?: number }
}

type Active = {
  info: Info
  process: Proc
  // Retained output ending at cursor, stored as an amortized O(1) chunk deque.
  chunks: string[]
  head: number
  length: number
  cursor: number
  subscribers: Map<object, Subscriber>
  listeners: Disp[]
}

function appendChunk(session: Active, chunk: string) {
  if (chunk.length === 0) return
  if (chunk.length >= BUFFER_LIMIT) {
    session.chunks = [chunk.slice(chunk.length - BUFFER_LIMIT)]
    session.head = 0
    session.length = BUFFER_LIMIT
    return
  }
  session.chunks.push(chunk)
  session.length += chunk.length
  while (
    session.head < session.chunks.length &&
    session.length - session.chunks[session.head].length >= BUFFER_LIMIT
  ) {
    session.length -= session.chunks[session.head].length
    session.chunks[session.head] = ""
    session.head += 1
  }
  if (session.head > COMPACT_HEAD_THRESHOLD && session.head * 2 >= session.chunks.length) {
    session.chunks = session.chunks.slice(session.head)
    session.head = 0
  }
}

function sliceBuffer(session: Active, from: number) {
  const end = session.cursor
  if (from >= end || session.length === 0) return ""
  const bufferStart = end - session.length
  const effectiveFrom = Math.max(from, end - BUFFER_LIMIT, bufferStart)
  let skip = effectiveFrom - bufferStart
  const parts: string[] = []
  for (let i = session.head; i < session.chunks.length; i++) {
    const chunk = session.chunks[i]
    if (skip >= chunk.length) {
      skip -= chunk.length
      continue
    }
    parts.push(skip > 0 ? chunk.slice(skip) : chunk)
    skip = 0
  }
  return parts.length === 1 ? parts[0] : parts.join("")
}

export const ID = Pty.ID
export type ID = Pty.ID

export const Info = Pty.Info
export type Info = Types.DeepMutable<typeof Info.Type>

export const CreateInput = Pty.CreateInput

export type CreateInput = typeof CreateInput.Type

export const UpdateInput = Pty.UpdateInput

export type UpdateInput = typeof UpdateInput.Type

export { Event } from "@opencode/schema/pty"

export type AttachInput = {
  // Absolute output cursor to replay from. -1 tails from the current end; omitted replays the full retained buffer.
  readonly cursor?: number
  // Callbacks fire synchronously from the native PTY data path; keep them non-blocking.
  readonly onData: (chunk: string) => void
  // Fired once when the session stops producing output: process exit (exitCode set), removal, or service teardown.
  readonly onEnd: (event: { exitCode?: number }) => void
}

export type Attachment = {
  // Retained output from the requested cursor to the current end.
  readonly replay: string
  // Absolute output cursor after replay.
  readonly cursor: number
  readonly write: (data: string) => void
  // Starts live delivery after the caller has applied replay and cursor metadata.
  readonly activate: () => void
  readonly detach: () => void
}

export class NotFoundError extends Schema.TaggedError<NotFoundError>()("Pty.NotFoundError", {
  ptyID: ID,
}) {}

export class ExitedError extends Schema.TaggedError<ExitedError>()("Pty.ExitedError", {
  ptyID: ID,
}) {}

/** The runtime cannot host pseudo-terminals, which need a local host process. */
export class UnavailableError extends Schema.TaggedError<UnavailableError>()("Pty.UnavailableError", {
  message: Schema.String,
}) {}

export interface Interface {
  readonly list: () => Effect.Effect<Info[]>
  readonly get: (id: ID) => Effect.Effect<Info, NotFoundError>
  readonly create: (input: CreateInput) => Effect.Effect<Info, UnavailableError>
  readonly update: (id: ID, input: UpdateInput) => Effect.Effect<Info, NotFoundError>
  readonly remove: (id: ID) => Effect.Effect<void, NotFoundError>
  readonly write: (id: ID, data: string) => Effect.Effect<void, NotFoundError>
  readonly attach: (id: ID, input: AttachInput) => Effect.Effect<Attachment, NotFoundError | ExitedError>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/Pty") {}

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const bus = yield* Bus.Service
    const environment = yield* Environment.Service
    const host = yield* EnvironmentHost.Service
    const location = yield* Location.Service
    const shell = yield* ShellSelect.Service
    const context = yield* Effect.context()
    const runFork = Effect.runForkWith(context)
    const sessions = new Map<ID, Active>()
    const exitOrder: ID[] = []

    function notifyEnd(session: Active, event: { exitCode?: number }) {
      for (const subscriber of session.subscribers.values()) {
        if (!subscriber.active) {
          subscriber.end = event
          continue
        }
        try {
          subscriber.onEnd(event)
        } catch {}
      }
      session.subscribers.clear()
    }

    function teardown(session: Active) {
      for (const listener of session.listeners) listener.dispose()
      session.listeners.length = 0
      session.chunks = []
      session.head = 0
      session.length = 0
      if (session.info.status === "running") {
        try {
          session.process.kill()
        } catch {}
      }
      notifyEnd(session, {})
    }

    yield* Effect.addFinalizer(() =>
      Effect.sync(() => {
        for (const session of sessions.values()) teardown(session)
        sessions.clear()
        exitOrder.length = 0
      }),
    )

    const requireSession = Effect.fn("Pty.requireSession")(function* (id: ID) {
      const session = sessions.get(id)
      if (!session) return yield* new NotFoundError({ ptyID: id })
      return session
    })

    const removeSession = Effect.fnUntraced(function* (id: ID) {
      const session = sessions.get(id)
      if (!session) return
      sessions.delete(id)
      const index = exitOrder.indexOf(id)
      if (index !== -1) exitOrder.splice(index, 1)
      yield* Effect.logInfo("removing session", { id })
      teardown(session)
      yield* bus.publish(Pty.Event.Deleted, { id: session.info.id })
    })

    const remove = Effect.fn("Pty.remove")(function* (id: ID) {
      yield* requireSession(id)
      yield* removeSession(id)
    })

    const list = Effect.fn("Pty.list")(function* () {
      return Array.from(sessions.values()).map((session) => session.info)
    })

    const get = Effect.fn("Pty.get")(function* (id: ID) {
      return (yield* requireSession(id)).info
    })

    const create = Effect.fn("Pty.create")(function* (input: CreateInput) {
      if (!host.available)
        return yield* new UnavailableError({ message: "PTY sessions are not available in this runtime" })
      if (!environment.local)
        return yield* new UnavailableError({ message: "PTY sessions are not available for this location" })
      const id = ID.ascending()
      const command = input.command || (yield* shell.resolve({ priority: "config" }))
      const args = ShellSelect.login(command) ? [...(input.args ?? []), "-l"] : [...(input.args ?? [])]
      const cwd = input.cwd || location.directory
      const env = {
        ...process.env,
        ...input.env,
        TERM: "xterm-256color",
        OPENCODE_TERMINAL: "1",
      } as Record<string, string>
      if (process.platform === "win32") {
        env.LC_ALL = "C.UTF-8"
        env.LC_CTYPE = "C.UTF-8"
        env.LANG = "C.UTF-8"
      }
      yield* Effect.logInfo("creating session", { id, cmd: command, args, cwd })
      const { spawn } = yield* Effect.promise(() => pty())
      const proc = yield* Effect.sync(() => spawn(command, args, { name: "xterm-256color", cwd, env }))
      const info: Info = {
        id,
        title: input.title || `Terminal ${id.slice(-4)}`,
        command,
        args,
        cwd,
        status: "running",
        pid: proc.pid,
      }
      const session: Active = {
        info,
        process: proc,
        chunks: [],
        head: 0,
        length: 0,
        cursor: 0,
        subscribers: new Map(),
        listeners: [],
      }
      sessions.set(id, session)
      session.listeners.push(
        proc.onData((chunk) => {
          session.cursor += chunk.length
          if (session.subscribers.size > 0) {
            for (const [token, subscriber] of session.subscribers.entries()) {
              if (!subscriber.active) {
                if (subscriber.pendingLength + chunk.length > PENDING_LIMIT) {
                  subscriber.pending.length = 0
                  subscriber.pendingLength = 0
                  subscriber.end = {}
                  session.subscribers.delete(token)
                  continue
                }
                subscriber.pending.push(chunk)
                subscriber.pendingLength += chunk.length
                continue
              }
              try {
                subscriber.onData(chunk)
              } catch {
                session.subscribers.delete(token)
              }
            }
          }
          appendChunk(session, chunk)
        }),
        proc.onExit(({ exitCode }) => {
          if (session.info.status === "exited") return
          session.info.status = "exited"
          session.info.exitCode = exitCode
          session.chunks = []
          session.head = 0
          session.length = 0
          notifyEnd(session, { exitCode })
          exitOrder.push(id)
          runFork(
            Effect.gen(function* () {
              yield* Effect.logInfo("session exited", { id, exitCode })
              yield* bus.publish(Pty.Event.Exited, { id, exitCode })
              while (exitOrder.length > EXITED_LIMIT) {
                const oldest = exitOrder[0]
                if (!oldest) break
                yield* removeSession(oldest)
              }
            }),
          )
        }),
      )
      yield* bus.publish(Pty.Event.Created, { info })
      return info
    })

    const update = Effect.fn("Pty.update")(function* (id: ID, input: UpdateInput) {
      const session = yield* requireSession(id)
      if (input.title) session.info.title = input.title
      if (input.size && session.info.status === "running") session.process.resize(input.size.cols, input.size.rows)
      yield* bus.publish(Pty.Event.Updated, { info: session.info })
      return session.info
    })

    const write = Effect.fn("Pty.write")(function* (id: ID, data: string) {
      const session = yield* requireSession(id)
      if (session.info.status === "running") session.process.write(data)
    })

    const attach = Effect.fn("Pty.attach")(function* (id: ID, input: AttachInput) {
      const session = yield* requireSession(id)
      if (session.info.status !== "running") return yield* new ExitedError({ ptyID: id })
      yield* Effect.logInfo("client attached to session", { id, directory: location.directory })
      const token = {}
      const subscriber: Subscriber = {
        onData: input.onData,
        onEnd: input.onEnd,
        active: false,
        detached: false,
        pending: [],
        pendingLength: 0,
      }
      session.subscribers.set(token, subscriber)
      const end = session.cursor
      const from =
        input.cursor === -1
          ? end
          : input.cursor !== undefined && Number.isSafeInteger(input.cursor)
            ? Math.max(0, input.cursor)
            : 0
      return {
        replay: sliceBuffer(session, from),
        cursor: end,
        write: (data: string) => {
          if (session.info.status === "running") session.process.write(data)
        },
        activate: () => {
          if (subscriber.active || subscriber.detached) return
          subscriber.active = true
          try {
            for (const chunk of subscriber.pending) subscriber.onData(chunk)
            subscriber.pending.length = 0
            subscriber.pendingLength = 0
            if (subscriber.end) subscriber.onEnd(subscriber.end)
          } catch {
            session.subscribers.delete(token)
          }
        },
        detach: () => {
          subscriber.detached = true
          subscriber.pending.length = 0
          subscriber.pendingLength = 0
          subscriber.end = undefined
          session.subscribers.delete(token)
        },
      }
    })

    return Service.of({ list, get, create, update, remove, write, attach })
  }),
)

export const node = makeLocationNode({
  service: Service,
  layer,
  deps: [Bus.node, Environment.node, EnvironmentHost.node, Location.node, ShellSelect.node],
})
