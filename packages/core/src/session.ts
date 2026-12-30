export * as Session from "./session.js"
export * from "./session/schema.js"

import { AI } from "@opencode/ai/effect"
import { DateTime, Effect, Layer, Context, Option, Stream } from "effect"
import { ListAnchor, ListCursor, ListFilter } from "@opencode/schema/session"
import { and, desc, eq } from "drizzle-orm"
import { Project } from "./project.js"
import { Model } from "@opencode/schema/model"
import { Location } from "./location.js"
import type { FileSystem } from "./filesystem.js"
import { SessionMessage } from "./session/message.js"
import { PromptInput } from "@opencode/schema/prompt-input"
import { Bus } from "./bus.js"
import { Instance } from "./instance/service.js"
import { Plugin } from "./plugin/service.js"
import { PluginHooks } from "./plugin/hooks.js"
import { Database } from "./database/database.js"
import { SessionProjector } from "./session/projector.js"
import { SessionMessageTable } from "./session/sql.js"
import { SessionBlob } from "./session/blob.js"
import { SessionSchema } from "./session/schema.js"
import { RelativePath } from "./schema.js"
import { Agent } from "@opencode/schema/agent"
import type { Permission } from "@opencode/schema/permission"
import { App } from "./app.js"
import { Slug } from "./util/slug.js"
import path from "path"
import { SessionRunner } from "./session/runner/index.js"
import { SessionStore } from "./session/store.js"
import { SessionExecution } from "./session/execution.js"
import {
  AttachmentError,
  BusyError,
  ClosedError,
  CompactionConflictError,
  FolderNotFoundError,
  ForkEmptyError,
  InboxConflictError,
  InvalidListCursorError,
  MessageDecodeError,
  MessageNotFoundError,
  NotFoundError,
  PromptConflictError,
  ShellStartError,
  SkillNotFoundError,
  SyntheticConflictError,
} from "./session/error.js"
import { Node } from "@opencode/util/effect/app-node"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { CodeModeRepl } from "./codemode/repl.js"
import { SessionEvent } from "./session/event.js"
import { SessionInbox } from "./session/inbox.js"
import { InstructionState } from "./session/instruction-state.js"
import { SessionGenerate } from "./session/generate.js"
import { SessionCommand } from "./session/command.js"
import type { SessionAttached } from "./session/attached.js"
import { SessionLineage } from "./session/lineage.js"
import { SessionSide } from "./session/side.js"
import {
  SessionMove,
  DestinationNotFoundError,
  DestinationNotDirectoryError,
  DestinationUnavailableError,
} from "./session/move.js"
import { SessionModelTransport } from "./session/model-transport.js"
import { aiClient } from "./effect/app-node-platform.js"
import { Snapshot } from "./snapshot.js"
import { Session } from "./session/session.js"
import { SessionDiff, TurnRangeError } from "./session/diff.js"
import { LocationServiceMap } from "./location-service-map.js"
import { FSUtil } from "@opencode/util/fs-util"
import type { EventLog } from "@opencode/schema/event-log"
import type { FileDiff } from "@opencode/schema/file-diff"
import { Job } from "./job.js"
import type { Command } from "./command.js"
import { Environment } from "./environment/index.js"
import { Environments } from "./environments.js"
import { SessionCwd } from "./session/cwd.js"
import { SessionEnvironment } from "./session/environment.js"
import { InstructionEntry } from "./session/instruction-entry.js"

// get project -> project.locations
//
// get all sessions
//

// - by project
//   - by subpath
// - by workspace (home is special)

export { ListAnchor, ListCursor }

export const ListInput = SessionStore.ListInput
export type ListInput = SessionStore.ListInput

const DefaultListLimit = 50

type CreateBaseInput = {
  id?: SessionSchema.ID
  title?: string
  agent?: Agent.ID
  model?: Model.Ref
  metadata?: SessionSchema.Metadata
  permissions?: Permission.Ruleset
  /** Experimental: a working directory for bare paths and commands; a child inherits its parent's when omitted. */
  cwd?: Environment.Place
}
type CreateInput = CreateBaseInput &
  ({ location: Location.Ref; parentID?: never } | { parentID: SessionSchema.ID; location?: never })

type CompactInput = Parameters<Session.Handle["compact"]>[0] & { sessionID: SessionSchema.ID }

type ForkInput = {
  sessionID: SessionSchema.ID
  before?: SessionMessage.ID
  /** Experimental: attach the fork to its source session (hidden from default lists/search; cascades on move/remove). */
  attach?: SessionAttached.Input
}

export {
  AttachmentError,
  BusyError,
  ClosedError,
  CompactionConflictError,
  FolderNotFoundError,
  ForkEmptyError,
  InboxConflictError,
  InvalidListCursorError,
  MessageDecodeError,
  MessageNotFoundError,
  NotFoundError,
  PromptConflictError,
  ShellStartError,
  SkillNotFoundError,
  SyntheticConflictError,
}
type InboxItemRef = { readonly sessionID: SessionSchema.ID; readonly inboxID: SessionMessage.ID }

export { DestinationNotFoundError, DestinationNotDirectoryError, DestinationUnavailableError }
export { TurnRangeError }

export interface Interface {
  /** A cursor carries the filters of the request that produced it, so filters passed with a cursor are ignored. */
  readonly list: (input?: ListFilter & { readonly limit?: number; readonly cursor?: ListCursor }) => Effect.Effect<
    {
      readonly data: SessionSchema.Info[]
      readonly cursor: { readonly previous?: ListCursor; readonly next?: ListCursor }
    },
    InvalidListCursorError
  >
  readonly create: (input: CreateInput) => Effect.Effect<SessionSchema.Info, NotFoundError | FolderNotFoundError>
  readonly fork: (
    input: ForkInput,
  ) => Effect.Effect<SessionSchema.Info, NotFoundError | MessageNotFoundError | ForkEmptyError>
  readonly get: (sessionID: SessionSchema.ID) => Effect.Effect<SessionSchema.Info, NotFoundError>
  /** Forks the session's current context into a /btw side thread titled and prompted with `question`. */
  readonly createSide: (
    input: SessionSide.CreateInput,
  ) => Effect.Effect<
    SessionSchema.Info,
    | Effect.Error<ReturnType<Interface["fork"]>>
    | Effect.Error<ReturnType<Interface["synthetic"]>>
    | Effect.Error<ReturnType<Interface["prompt"]>>
  >
  /** Forks attached to this session, newest first, optionally filtered by source. */
  readonly listAttached: (
    sessionID: SessionSchema.ID,
    source?: string,
  ) => Effect.Effect<SessionSchema.Info[], NotFoundError>
  readonly attachedParent: SessionStore.Interface["attachedParent"]
  /** The session's /btw side threads, newest first. */
  readonly listSides: (sessionID: SessionSchema.ID) => Effect.Effect<SessionSchema.Info[], NotFoundError>
  readonly sideParent: SessionStore.Interface["sideParent"]
  readonly environment: (input: {
    readonly sessionID: SessionSchema.ID
    readonly variables?: SessionEnvironment.Variables
  }) => Effect.Effect<SessionEnvironment.Variables | undefined, NotFoundError>
  readonly view: (input: { sessionID: SessionSchema.ID; idle: number }) => Effect.Effect<void, NotFoundError>
  readonly remove: (sessionID: SessionSchema.ID) => Effect.Effect<void, NotFoundError>
  readonly messages: (
    input: SessionStore.MessagesInput,
  ) => Effect.Effect<SessionMessage.Info[], NotFoundError | MessageDecodeError>
  readonly message: (input: {
    sessionID: SessionSchema.ID
    messageID: SessionMessage.ID
  }) => Effect.Effect<SessionMessage.Info | undefined>
  /** Experimental: {@link Interface.messages} with files stored in `blob` left as `media:` refs when the session's location enables `experimental.media_blob`. */
  readonly messagesWithRefs: (
    input: SessionStore.MessagesInput,
  ) => Effect.Effect<SessionMessage.MediaInfo[], NotFoundError | MessageDecodeError>
  /** Experimental: {@link Interface.message} with files stored in `blob` left as `media:` refs when the session's location enables `experimental.media_blob`. */
  readonly messageWithRefs: (input: {
    sessionID: SessionSchema.ID
    messageID: SessionMessage.ID
  }) => Effect.Effect<SessionMessage.MediaInfo | undefined>
  readonly context: (
    sessionID: SessionSchema.ID,
  ) => Effect.Effect<SessionMessage.Info[], NotFoundError | MessageDecodeError>
  /** Structured diffs of the files changed by a turn or range of turns; see `SessionDiff.turn`. */
  readonly diff: (input: {
    readonly sessionID: SessionSchema.ID
    readonly from?: SessionMessage.ID
    readonly to?: SessionMessage.ID
    readonly context?: number
  }) => Effect.Effect<
    readonly FileDiff.Info[],
    NotFoundError | MessageNotFoundError | TurnRangeError | Snapshot.Error | FileSystem.DirectoryNotFoundError
  >
  /**
   * Durable admitted session work not yet visible in projected history,
   * ordered by admission. Includes unpromoted user and synthetic inputs and
   * unhandled compaction barriers.
   */
  readonly inbox: (sessionID: SessionSchema.ID) => Effect.Effect<SessionInbox.Info[], NotFoundError>
  /** Experimental: {@link Interface.inbox} with files stored in `blob` left as `media:` refs when the session's location enables `experimental.media_blob`. */
  readonly inboxWithRefs: (sessionID: SessionSchema.ID) => Effect.Effect<SessionInbox.MediaInfo[], NotFoundError>
  readonly cancelInbox: (input: InboxItemRef) => Effect.Effect<void, NotFoundError | InboxConflictError>
  readonly steerInbox: (input: InboxItemRef) => Effect.Effect<void, NotFoundError | InboxConflictError>
  readonly queueInbox: (input: InboxItemRef) => Effect.Effect<void, NotFoundError | InboxConflictError>
  /**
   * Durable, ordered session log read. Replays durable session bus after
   * the exclusive `after` cursor, emits a `Synced` marker at the captured
   * replay watermark, then continues live when `follow` is set.
   * The marker's seq may exceed the last emitted event because other durable
   * bus share the aggregate's sequence space.
   */
  readonly log: (input: {
    sessionID: SessionSchema.ID
    after?: number
    follow?: boolean
  }) => Stream.Stream<SessionEvent.DurableEvent | EventLog.Synced, NotFoundError>
  readonly switchAgent: (input: { sessionID: SessionSchema.ID; agent: Agent.ID }) => Effect.Effect<void, NotFoundError>
  readonly switchModel: (input: { sessionID: SessionSchema.ID; model: Model.Ref }) => Effect.Effect<void, NotFoundError>
  readonly rename: (input: { sessionID: SessionSchema.ID; title: string }) => Effect.Effect<void, NotFoundError>
  readonly archive: (sessionID: SessionSchema.ID) => Effect.Effect<void, NotFoundError>
  readonly unarchive: (sessionID: SessionSchema.ID) => Effect.Effect<void, NotFoundError>
  readonly setMetadata: (input: {
    sessionID: SessionSchema.ID
    metadata: SessionSchema.Metadata
  }) => Effect.Effect<void, NotFoundError>
  readonly setPermissions: (input: {
    sessionID: SessionSchema.ID
    permissions: Permission.Ruleset
  }) => Effect.Effect<void, NotFoundError>
  /** Experimental: the Session's working directory, if one was set. */
  readonly cwd: (sessionID: SessionSchema.ID) => Effect.Effect<Environment.Place | undefined, NotFoundError>
  /** Experimental: set or clear the Session's working directory; undefined clears it. */
  readonly setCwd: (input: {
    sessionID: SessionSchema.ID
    cwd: Environment.Place | undefined
  }) => Effect.Effect<void, NotFoundError>
  readonly move: SessionMove.Interface["move"]
  readonly prompt: (
    input: Parameters<Session.Handle["prompt"]>[0] & { sessionID: SessionSchema.ID },
    /** A bounded durability step after successful admission and wake, in the same interruption mask. */
    onAccepted?: Effect.Effect<void>,
  ) => ReturnType<Session.Handle["prompt"]>
  /** Generates text from current Session context without admitting input or mutating history. Its usage counts toward the Session's totals. */
  readonly generate: (
    input: Omit<SessionGenerate.Input, "session"> & { sessionID: SessionSchema.ID },
  ) => Effect.Effect<SessionGenerate.Result, NotFoundError | SessionGenerate.Error>
  readonly command: (input: {
    sessionID: SessionSchema.ID
    command: string
    text: string
    files?: PromptInput.Prompt["files"]
    agents?: PromptInput.Prompt["agents"]
    skills?: PromptInput.Prompt["skills"]
    delivery?: SessionInbox.Delivery
  }) => Effect.Effect<
    void,
    NotFoundError | Command.NotFoundError | Command.ExecutionError | FileSystem.DirectoryNotFoundError
  >
  readonly shell: (
    input: Parameters<Session.Handle["shell"]>[0] & { sessionID: SessionSchema.ID },
  ) => ReturnType<Session.Handle["shell"]>
  readonly skill: (
    input: Parameters<Session.Handle["skill"]>[0] & { sessionID: SessionSchema.ID },
  ) => ReturnType<Session.Handle["skill"]>
  readonly compact: (
    input: CompactInput,
  ) => Effect.Effect<SessionInbox.Compaction, NotFoundError | ClosedError | CompactionConflictError>
  readonly wait: (id: SessionSchema.ID) => Effect.Effect<void, NotFoundError>
  readonly active: Effect.Effect<ReadonlySet<SessionSchema.ID>>
  readonly background: (sessionID: SessionSchema.ID) => Effect.Effect<void, NotFoundError>
  readonly resume: (
    sessionID: SessionSchema.ID,
  ) => Effect.Effect<void, NotFoundError | ClosedError | SessionRunner.RunError>
  readonly interrupt: (sessionID: SessionSchema.ID, options?: { readonly resume?: boolean }) => Effect.Effect<boolean>
  readonly synthetic: (
    input: Parameters<Session.Handle["synthetic"]>[0] & { sessionID: SessionSchema.ID },
  ) => ReturnType<Session.Handle["synthetic"]>
  readonly revert: {
    readonly stage: (input: {
      sessionID: SessionSchema.ID
      messageID: SessionMessage.ID
      files?: boolean
    }) => Effect.Effect<
      SessionSchema.Revert,
      NotFoundError | MessageNotFoundError | BusyError | Snapshot.Error | FileSystem.DirectoryNotFoundError
    >
    readonly clear: (
      sessionID: SessionSchema.ID,
    ) => Effect.Effect<void, NotFoundError | BusyError | Snapshot.Error | FileSystem.DirectoryNotFoundError>
    readonly commit: (sessionID: SessionSchema.ID) => Effect.Effect<void, NotFoundError | BusyError>
  }
}

export class Service extends Context.Service<Service, Interface>()("@opencode/Session") {}

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const app = yield* App.Service
    const database = yield* Database.Service
    const fs = yield* FSUtil.Service
    const db = database.db
    const bus = yield* Bus.Service
    const projects = yield* Project.Service
    const execution = yield* SessionExecution.Service
    const llm = yield* AI.Service
    const transport = yield* SessionModelTransport.Service
    const store = yield* SessionStore.Service
    const instances = yield* Instance.Service
    const moves = yield* SessionMove.Service
    const jobs = yield* Job.Service
    const repl = yield* CodeModeRepl.Service
    const environments = yield* SessionEnvironment.Service
    const locations = yield* LocationServiceMap.Service
    const environmentLookup = yield* Environments.Service
    const sessions = yield* Session.make()
    const mediaBlob = (session: SessionSchema.Info) => SessionBlob.enabledFor(instances, session)
    // An unreachable environment, such as an offline machine or a cold sandbox, doesn't count as missing.
    const folderMissing = (location: Location.Ref) =>
      Effect.gen(function* () {
        const id = Environment.ID.make(location.workspaceID ?? Environment.localID)
        if ((yield* environmentLookup.availability(id))._tag !== "Ready") return false
        const environment = yield* environmentLookup.get(id)
        return !(yield* Environment.exists(environment.files, location.directory))
      }).pipe(Effect.orElseSucceed(() => false))
    const isDurableSessionEvent = (item: Bus.LogItem): item is SessionEvent.DurableEvent =>
      Object.hasOwn(SessionEvent.Durable.cases, item.type)

    const fork = Effect.fn("Session.fork")(function* (input: ForkInput) {
      const parent = yield* sessions.operations.get(input.sessionID)
      // A staged revert hides its message and everything after it, so a full fork stops before it.
      const before = input.before ?? parent.revert?.messageID
      const byParent = SessionLineage.where(yield* SessionLineage.resolve(db, input.sessionID))
      const boundary = yield* db
        .select({ id: SessionMessageTable.id })
        .from(SessionMessageTable)
        .where(and(byParent, before ? eq(SessionMessageTable.id, before) : undefined))
        .orderBy(desc(SessionMessageTable.seq))
        .limit(1)
        .get()
        .pipe(Effect.orDie)
      if (!boundary && input.before)
        return yield* new MessageNotFoundError({
          sessionID: input.sessionID,
          messageID: input.before,
        })
      if (!boundary) return yield* new ForkEmptyError({ sessionID: input.sessionID })
      const sessionID = SessionSchema.ID.create()
      const inherited = yield* db
        .transaction(() =>
          Effect.all({
            instructions: InstructionState.current(db, parent.id),
            instructionEntries: InstructionEntry.snapshot(db, parent.id),
          }),
        )
        .pipe(Effect.orDie)
      // The projector seeds the fork from the parent's instruction state at the boundary when it can; these newest
      // values are its fallback.
      // The parent's location, not the caller's, decides whether the fork references history or stores copied media as blobs.
      const referenced = yield* SessionLineage.enabledFor(instances, parent)
      const media = referenced ? false : yield* mediaBlob(parent)
      yield* bus
        .publish(
          SessionEvent.Forked,
          {
            sessionID,
            parentID: parent.id,
            boundary: { type: before ? "before" : "through", messageID: boundary.id },
            ...inherited,
          },
          input.attach
            ? {
                metadata: {
                  attachedSource: input.attach.source,
                  ...(input.attach.source === SessionSide.SOURCE ? { sideThread: true } : {}),
                },
              }
            : undefined,
        )
        .pipe(
          Effect.provideService(SessionBlob.ForkMedia, media),
          Effect.provideService(SessionLineage.ForkReferenced, referenced),
        )
      const forked = yield* sessions.operations.get(sessionID).pipe(Effect.orDie)
      // An attached fork supplies its own notice instead of running ordinary fork hooks.
      if (input.attach) return forked
      yield* Effect.gen(function* () {
        yield* Plugin.awaitActivation
        const hooks = yield* PluginHooks.Service
        yield* hooks.trigger("session", "fork", { sessionID })
      }).pipe(
        instances.provide(forked),
        Effect.catchCause((cause) => Effect.logWarning("fork hook failed", { sessionID, cause })),
      )
      return forked
    })

    const result = Service.of({
      create: Effect.fn("Session.create")(function* (input) {
        const sessionID = input.id ?? SessionSchema.ID.create()
        const recorded = yield* store.get(sessionID)
        if (recorded) return recorded
        const parent = input.parentID ? yield* store.get(input.parentID) : undefined
        if (input.parentID && parent === undefined) return yield* new NotFoundError({ sessionID: input.parentID })
        if (parent && (yield* folderMissing(parent.location)))
          return yield* new FolderNotFoundError({ directory: parent.location.directory })
        const location = parent?.location ?? (input.location && LocationServiceMap.canonical(input.location))
        if (location === undefined)
          return yield* Effect.die(new Error("Session.create requires either location or an existing parentID"))
        const project = yield* projects.resolve(location.directory, {
          local: location.workspaceID === undefined,
          workspaceID: location.workspaceID,
        })
        const projected = yield* bus
          .publish(
            SessionEvent.Created,
            {
              sessionID,
              slug: Slug.create(),
              version: app.version,
              projectID: project.id,
              parentID: input.parentID,
              location,
              subpath: RelativePath.make(path.relative(project.directory, location.directory).replaceAll("\\", "/")),
              title: input.title,
              agent: input.agent,
              // Children inherit metadata and permissions the way they inherit
              // location, so host policies that read them treat the family uniformly.
              metadata: input.metadata ?? parent?.metadata,
              permissions: input.permissions ?? parent?.permissions,
              model: input.model,
            },
            { location },
          )
          .pipe(
            Effect.as({ type: "created" } as const),
            Effect.catchDefect((defect) => {
              if (!(defect instanceof SessionProjector.SessionAlreadyProjected)) {
                return Effect.die(defect)
              }
              // Concurrent creation lost the projection race. The existing Session identity wins.
              return store
                .get(sessionID)
                .pipe(
                  Effect.flatMap((session) =>
                    session ? Effect.succeed({ type: "existing", session } as const) : Effect.die(defect),
                  ),
                )
            }),
          )
        if (projected.type === "existing") return projected.session
        const inherited =
          input.cwd === undefined && input.parentID ? yield* SessionCwd.read(db, input.parentID) : undefined
        const cwd = input.cwd ?? inherited
        if (cwd) yield* SessionCwd.write(db, sessionID, cwd)
        // TODO: Restore recorded sessions onto replacement synchronized workspaces in a future API slice.
        return yield* result.get(sessionID).pipe(Effect.orDie)
      }),
      fork: (input) => fork(input),
      get: sessions.operations.get,
      createSide: Effect.fn("Session.createSide")(function* (input) {
        const thread = yield* fork({ sessionID: input.sessionID, attach: { source: SessionSide.SOURCE } })
        yield* result.rename({ sessionID: thread.id, title: SessionSide.title(input.question) })
        yield* result.synthetic({
          sessionID: thread.id,
          text: SessionSide.notice,
          description: SessionSide.noticeDescription,
          metadata: { notice: SessionSide.NOTICE_KIND },
          resume: false,
        })
        yield* result.prompt({ sessionID: thread.id, text: input.question })
        return yield* result.get(thread.id)
      }),
      attachedParent: store.attachedParent,
      listAttached: Effect.fn("Session.listAttached")(function* (sessionID, source) {
        yield* result.get(sessionID)
        return yield* store.listAttached(sessionID, source)
      }),
      sideParent: store.sideParent,
      listSides: (sessionID) => result.listAttached(sessionID, SessionSide.SOURCE),
      environment: Effect.fn("Session.environment")(function* (input) {
        yield* result.get(input.sessionID)
        if (input.variables !== undefined) yield* environments.set(input.sessionID, input.variables)
        return yield* environments.get(input.sessionID)
      }),
      view: (input) => sessions.operations.view(input.sessionID, input),
      remove: Effect.fn("Session.remove")(function* (sessionID) {
        yield* result.get(sessionID)
        yield* execution.interrupt(sessionID)
        yield* execution.awaitIdle(sessionID)
        yield* jobs.cancelSession(sessionID)
        yield* transport.close(sessionID)
        const attached = yield* store.listAttached(sessionID)
        const children = yield* store.list({ parentID: sessionID })
        const removeChild = (child: SessionSchema.Info) =>
          result.remove(child.id).pipe(Effect.catchTag("Session.NotFoundError", () => Effect.void))
        // Attached forks have no parentID report path, so remove them before the parent to avoid
        // materializing shared history into a fork that is about to be deleted.
        yield* Effect.forEach(attached, removeChild, { concurrency: 1, discard: true })
        // Delete the parent before its subagents: an interrupted child settles through the report
        // path, and a report admitted just before the parent's deletion wakes an execution whose
        // lifecycle write then fails on the deleted row.
        yield* environments.clear(sessionID)
        yield* bus.publish(SessionEvent.Deleted, { sessionID })
        yield* bus.remove(sessionID)
        yield* Effect.forEach(children, removeChild, { concurrency: 1, discard: true })
      }),
      list: Effect.fn("Session.list")(function* (input = {}) {
        const filter =
          input.cursor === undefined
            ? input
            : yield* ListCursor.parse(input.cursor).pipe(Effect.mapError(() => new InvalidListCursorError()))
        const data = yield* store.list({ ...filter, limit: input.limit ?? DefaultListLimit })
        const first = data[0]
        const last = data.at(-1)
        return {
          data,
          cursor: {
            previous: first
              ? ListCursor.make({
                  ...filter,
                  anchor: { id: first.id, time: DateTime.toEpochMillis(first.time.updated), direction: "previous" },
                })
              : undefined,
            next: last
              ? ListCursor.make({
                  ...filter,
                  anchor: { id: last.id, time: DateTime.toEpochMillis(last.time.updated), direction: "next" },
                })
              : undefined,
          },
        }
      }),
      messages: Effect.fn("Session.messages")(function* (input) {
        yield* result.get(input.sessionID)
        return yield* store.messages(input)
      }),
      message: (input) => sessions.operations.message(input.sessionID, input.messageID),
      messagesWithRefs: Effect.fn("Session.messagesWithRefs")(function* (input) {
        const session = yield* result.get(input.sessionID)
        if (!(yield* mediaBlob(session))) return yield* store.messages(input)
        return yield* store.messagesWithRefs(input)
      }),
      messageWithRefs: Effect.fn("Session.messageWithRefs")(function* (input) {
        const session = yield* result.get(input.sessionID).pipe(Effect.option)
        if (Option.isNone(session)) return undefined
        if (!(yield* mediaBlob(session.value))) return yield* result.message(input)
        const stored = yield* store.messageWithRefs(input.messageID)
        if (!stored) return undefined
        if (stored.sessionID === input.sessionID) return stored.message
        if (!(yield* SessionLineage.hasMessage(db, input.sessionID, input.messageID))) return undefined
        return SessionLineage.stripInherited(stored.message, stored.sessionID, input.sessionID)
      }),
      context: Effect.fn("Session.context")(function* (sessionID) {
        yield* result.get(sessionID)
        return yield* store.context(sessionID)
      }),
      diff: Effect.fn("Session.diff")(function* (input) {
        const session = yield* result.get(input.sessionID)
        const active = yield* execution.isActive(input.sessionID)
        return yield* SessionDiff.turn(db, locations, {
          session,
          active,
          from: input.from,
          to: input.to,
          context: input.context,
        })
      }),
      inbox: sessions.operations.inbox,
      inboxWithRefs: Effect.fn("Session.inboxWithRefs")(function* (sessionID) {
        const session = yield* result.get(sessionID)
        if (!(yield* mediaBlob(session))) return yield* result.inbox(sessionID)
        return yield* SessionInbox.listWithRefs(db, sessionID)
      }),
      cancelInbox: (input) => sessions.operations.cancelInbox(input.sessionID, input.inboxID),
      steerInbox: (input) => sessions.operations.steerInbox(input.sessionID, input.inboxID),
      queueInbox: (input) => sessions.operations.queueInbox(input.sessionID, input.inboxID),
      log: (input) =>
        Stream.unwrap(
          result
            .get(input.sessionID)
            .pipe(Effect.as(bus.log({ aggregateID: input.sessionID, after: input.after, follow: input.follow }))),
        ).pipe(
          Stream.filter(
            (item): item is SessionEvent.DurableEvent | EventLog.Synced =>
              Bus.isSynced(item) || isDurableSessionEvent(item),
          ),
        ),
      prompt: (input, onAccepted) => sessions.operations.prompt(input.sessionID, input, onAccepted),
      generate: Effect.fn("Session.generate")(function* (input) {
        const session = yield* result.get(input.sessionID)
        const { sessionID: _, ...rest } = input
        return yield* SessionGenerate.generate({ ...rest, session }).pipe(
          Effect.provideService(FSUtil.Service, fs),
          Effect.provideService(Instance.Service, instances),
          Effect.provideService(Database.Service, database),
          Effect.provideService(AI.Service, llm),
          Effect.provideService(Bus.Service, bus),
        )
      }),
      command: Effect.fn("Session.command")(function* (input) {
        const session = yield* result.get(input.sessionID)
        return yield* SessionCommand.execute({ ...input, session }).pipe(
          Effect.provideService(Instance.Service, instances),
        )
      }),
      shell: (input) => sessions.operations.shell(input.sessionID, input),
      skill: (input) => sessions.operations.skill(input.sessionID, input),
      switchAgent: (input) => sessions.operations.switchAgent(input.sessionID, input),
      switchModel: (input) => sessions.operations.switchModel(input.sessionID, input),
      rename: (input) => sessions.operations.rename(input.sessionID, input),
      archive: sessions.operations.archive,
      unarchive: sessions.operations.unarchive,
      setMetadata: (input) => sessions.operations.setMetadata(input.sessionID, input),
      setPermissions: (input) => sessions.operations.setPermissions(input.sessionID, input),
      cwd: Effect.fn("Session.cwd")(function* (sessionID) {
        yield* result.get(sessionID)
        return yield* SessionCwd.read(db, sessionID)
      }),
      setCwd: Effect.fn("Session.setCwd")(function* (input) {
        yield* result.get(input.sessionID)
        yield* SessionCwd.write(db, input.sessionID, input.cwd)
      }),
      move: moves.move,
      compact: (input) => sessions.operations.compact(input.sessionID, input),
      wait: sessions.operations.wait,
      active: execution.active,
      background: Effect.fn("Session.background")(function* (sessionID) {
        yield* result.get(sessionID)
        const backgrounded = yield* jobs.backgroundAll({ sessionID })
        if (backgrounded.length === 0) return
        const active = new Set(repl.activeRuns(sessionID))
        for (const job of backgrounded) {
          if (job.type === "codemode" && active.has(job.id)) repl.markBackground(sessionID, job.id)
        }
        yield* result
          .synthetic({
            sessionID,
            text: [
              "User requested that active blocking work be moved to the background.",
              "",
              "Backgrounded work:",
              ...backgrounded.map((job) => `- ${job.type}: ${job.title && job.title.length > 0 ? job.title : job.id}`),
              "",
              "The backgrounded work is still unfinished. Move on to other work if you can. If there is nothing else useful to do, finish your response. Do not wait, sleep, poll, or report the backgrounded work as complete until a later completion notification is added to the conversation.",
            ].join("\n"),
          })
          .pipe(Effect.catchTag("Session.SyntheticConflictError", Effect.die))
      }),
      resume: sessions.operations.resume,
      synthetic: (input) => sessions.operations.synthetic(input.sessionID, input),
      interrupt: sessions.operations.interrupt,
      revert: {
        stage: (input) =>
          sessions.operations.revert.stage(input.sessionID, {
            messageID: input.messageID,
            files: input.files,
            beforeRestore: Effect.gen(function* () {
              const active = new Set(repl.activeRuns(input.sessionID))
              const ids = new Set(repl.backgroundRuns(input.sessionID))
              for (const recovery of yield* jobs.runningBackground) {
                if (
                  recovery.kind === "codemode" &&
                  recovery.sessionID === input.sessionID &&
                  active.has(recovery.jobID)
                )
                  ids.add(recovery.jobID)
              }
              yield* Effect.forEach(ids, (runID) => jobs.cancel(runID), { discard: true })
            }),
          }),
        clear: sessions.operations.revert.clear,
        commit: sessions.operations.revert.commit,
      },
    })

    return result
  }),
)

export const node: LayerNode.Provider<Service, never, typeof Node.tags.values.global> = Node.makeGlobalNode({
  service: Service,
  layer,
  deps: [
    CodeModeRepl.node,
    Job.node,
    SessionEnvironment.node,
    Database.node,
    Bus.node,
    Project.node,
    SessionExecution.node,
    SessionModelTransport.node,
    aiClient,
    SessionStore.node,
    Instance.node,
    SessionInbox.node,
    SessionMove.node,
    SessionProjector.node,
    LocationServiceMap.node,
    Environments.node,
    FSUtil.node,
    App.node,
  ],
})
