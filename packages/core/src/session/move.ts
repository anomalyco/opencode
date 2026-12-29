export * as SessionMove from "./move.js"

import type { Session } from "@opencode/schema/session"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"
import { Cause, Context, Effect, Layer, Schema } from "effect"
import path from "path"
import { Bus } from "../bus.js"
import { Database } from "../database/database.js"
import { FileAccess } from "../file-access.js"
import { Instance } from "../instance/service.js"
import { Location } from "../location.js"
import { LocationServiceMap } from "../location-service-map.js"
import { Project } from "../project.js"
import { AbsolutePath, RelativePath } from "../schema.js"
import { NotFoundError } from "./error.js"
import { SessionEvent } from "./event.js"
import { SessionExecution } from "./execution.js"
import { SessionInbox } from "./inbox.js"
import { SessionMessage } from "./message.js"
import { SessionModelTransport } from "./model-transport.js"
import { SessionProjector } from "./projector.js"
import { SessionRunner } from "./runner/index.js"
import { SessionStore } from "./store.js"

export class DestinationNotFoundError extends Schema.TaggedError<DestinationNotFoundError>()(
  "Session.DestinationNotFoundError",
  { directory: AbsolutePath },
) {}

export class DestinationNotDirectoryError extends Schema.TaggedError<DestinationNotDirectoryError>()(
  "Session.DestinationNotDirectoryError",
  { directory: AbsolutePath },
) {}

export class DestinationUnavailableError extends Schema.TaggedError<DestinationUnavailableError>()(
  "Session.DestinationUnavailableError",
  { directory: AbsolutePath },
) {}

export interface Interface {
  readonly move: (input: {
    sessionID: Session.ID
    directory: AbsolutePath
    workspaceID?: Location.Ref["workspaceID"]
    delivery?: SessionInbox.Delivery
  }) => Effect.Effect<
    void,
    NotFoundError | DestinationNotFoundError | DestinationNotDirectoryError | DestinationUnavailableError
  >
}

export class Service extends Context.Service<Service, Interface>()("@opencode/SessionMove") {}

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const fs = yield* FSUtil.Service
    const global = yield* Global.Service
    const projects = yield* Project.Service
    const locations = yield* LocationServiceMap.Service
    const store = yield* SessionStore.Service
    const execution = yield* SessionExecution.Service
    const instances = yield* Instance.Service
    const admission = yield* SessionInbox.Service
    const modelTransport = yield* SessionModelTransport.Service
    const database = yield* Database.Service
    const bus = yield* Bus.Service

    const get = Effect.fn("SessionMove.get")(function* (sessionID: Session.ID) {
      const session = yield* store.get(sessionID)
      if (!session) return yield* new NotFoundError({ sessionID })
      return session
    })

    const resolveDestination = Effect.fn("SessionMove.resolveDestination")(function* (
      session: Session.Info,
      input: Parameters<Interface["move"]>[0],
    ) {
      // Resolved like a tool's path: `~`, `~/` and, on Windows, `~\` expand to the home directory.
      const requested = AbsolutePath.make(
        FileAccess.resolvePath(session.location.directory, input.directory.trim(), global.home),
      )
      const info = yield* fs.stat(requested).pipe(Effect.orElseSucceed(() => undefined))
      if (!info) return yield* new DestinationNotFoundError({ directory: requested })
      if (info.type !== "Directory") return yield* new DestinationNotDirectoryError({ directory: requested })
      // Symlinks are resolved like the project directory's, so the subpath stays inside the project.
      const directory = AbsolutePath.make(yield* fs.resolve(requested))
      const project = yield* projects.resolve(directory)
      const destination: SessionInbox.MovePayload = {
        location: Location.Ref.make({ directory, workspaceID: input.workspaceID }),
        projectID: project.id,
        subpath: RelativePath.make(path.relative(project.directory, directory).replaceAll("\\", "/")),
      }
      yield* locations.contextEffect(destination.location).pipe(
        Effect.scoped,
        Effect.catchCause((cause) => {
          if (Cause.hasInterruptsOnly(cause))
            return Effect.failCause(Cause.fromReasons<never>(cause.reasons.filter(Cause.isInterruptReason)))
          return Effect.logWarning("session move destination unavailable", { directory, cause }).pipe(
            Effect.andThen(Effect.fail(new DestinationUnavailableError({ directory }))),
          )
        }),
      )
      return destination
    })

    const sourceUnavailable = Effect.fn("SessionMove.sourceUnavailable")(function* (session: Session.Info) {
      if (yield* SessionExecution.isBusy(database, execution, session.id)) return false
      if (!(yield* fs.isDir(session.location.directory))) return true
      return yield* SessionRunner.Service.pipe(
        instances.provide(session),
        Effect.as(false),
        Effect.catchCause((cause) =>
          Cause.hasInterrupts(cause)
            ? Effect.failCause(Cause.fromReasons<never>(cause.reasons.filter(Cause.isInterruptReason)))
            : Effect.succeed(true),
        ),
      )
    })

    const service: Interface = Service.of({
      move: Effect.fn("SessionMove.move")(function* (input) {
        const session = yield* get(input.sessionID)
        const destination = yield* resolveDestination(session, input)
        // Probe outside the inbox lock so cancellation remains available during initialization.
        const unavailable = yield* sourceUnavailable(session)
        // An idle Session applies the move directly; only an active execution needs the inbox handoff.
        const active = yield* SessionExecution.isBusy(database, execution, input.sessionID)
        const item = SessionInbox.Item.make({
          type: "move",
          payload: destination,
          delivery: input.delivery ?? "steer",
        })
        yield* admission.serialized(
          input.sessionID,
          Effect.gen(function* () {
            const latest = yield* get(input.sessionID)
            // Recover directly when the source cannot run or the Session is idle; active runners retain
            // their step-boundary handoff. Recheck activity because one can start while the source is probed.
            if (
              (unavailable || !active) &&
              latest.location.directory === session.location.directory &&
              latest.location.workspaceID === session.location.workspaceID &&
              !(yield* SessionExecution.isBusy(database, execution, input.sessionID))
            ) {
              // Close the warm connection so the first turn in the destination reconnects
              // with its provider configuration.
              yield* modelTransport.close(input.sessionID)
              const cancellations = (yield* SessionInbox.moveIDs(database.db, input.sessionID)).map(
                (item) => [SessionEvent.InboxCancelled, { sessionID: input.sessionID, inboxID: item.id }] as const,
              )
              const moved = [SessionEvent.Moved, { sessionID: input.sessionID, ...destination }] as const
              const first = cancellations[0]
              if (!first) yield* bus.publish(...moved).pipe(Effect.asVoid)
              else yield* bus.publishAll([first, ...cancellations.slice(1), moved])
              return
            }
            yield* admission
              .admit({
                id: SessionMessage.ID.create(),
                sessionID: input.sessionID,
                item,
                wake: true,
              })
              .pipe(Effect.orDie)
          }),
        )
        // An admitted move rang the doorbell; a direct move rings nothing, so the Session only drains
        // work that already rang it (an idle move must not promote a parked notice into a new turn).
        yield* execution.poke(input.sessionID)
        const children = [
          ...(yield* store.list({ directory: session.location.directory, parentID: session.id })),
          ...(yield* store.listSides(session.id)).filter(
            (side) => side.location.directory === session.location.directory,
          ),
        ]
        yield* Effect.forEach(
          children.filter((child) => child.location.workspaceID === session.location.workspaceID),
          (child) =>
            service
              .move({
                sessionID: child.id,
                directory: destination.location.directory,
                workspaceID: input.workspaceID,
                delivery: input.delivery,
              })
              .pipe(
                Effect.catch((error) =>
                  Effect.logWarning("session move did not reach child", { sessionID: child.id, error }),
                ),
              ),
          { discard: true },
        )
      }),
    })
    return service
  }),
)

export const node = makeGlobalNode({
  service: Service,
  layer,
  deps: [
    FSUtil.node,
    Global.node,
    Project.node,
    LocationServiceMap.node,
    SessionStore.node,
    SessionExecution.node,
    Instance.node,
    SessionInbox.node,
    SessionModelTransport.node,
    Database.node,
    Bus.node,
    SessionProjector.node,
  ],
})
