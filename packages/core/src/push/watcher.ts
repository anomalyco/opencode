export * as PushWatcher from "./watcher.js"

import { Context, Effect, Exit, Layer, Option, Schema, Scope, Stream } from "effect"
import type { PushDelivery } from "@opencode/plugin/effect/push"
import { Form } from "@opencode/schema/form"
import { Permission } from "@opencode/schema/permission"
import { SessionError } from "@opencode/schema/session-error"
import { SessionEvent } from "@opencode/schema/session-event"
import { SessionMessage } from "@opencode/schema/session-message"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { Bus } from "../bus.js"
import { Job } from "../job.js"
import { LocationServiceMap } from "../location-service-map.js"
import { PluginHooks } from "../plugin/hooks.js"
import { Session } from "../session.js"
import { SessionBackground } from "../session/background.js"
import { PushList } from "./list.js"
import { PushSender } from "./sender.js"

// A client with the session already open reports the view the moment the turn ends, whether or not anyone is
// looking. Only a later view counts as the user having seen it.
const viewedAfter = 5_000

const bodies = {
  succeeded: "Finished",
  failed: "Failed",
}

// The tool call a question form was asked from, as the question tool records it.
const Tool = Schema.Struct({ messageID: Schema.String, id: Schema.String })

const layer = Layer.effectDiscard(
  Effect.gen(function* () {
    const bus = yield* Bus.Service
    const sessions = yield* Session.Service
    const jobs = yield* Job.Service
    const list = yield* PushList.Service
    const sender = yield* PushSender.Service
    const locations = yield* LocationServiceMap.Service
    const scope = yield* Scope.Scope
    const stepped = new Set<Session.ID>()
    // Permission requests each session is waiting on. An interrupted request gets no reply, so the end of the
    // session's execution clears its notification instead.
    const asking = new Map<Session.ID, Set<string>>()
    // Notifications whose push hooks are still running. Nothing has been sent for them yet, so the sender can't clear
    // them; a clear marks them instead, and a marked one isn't sent when its hook returns.
    const hooking = new Set<{ readonly notification: PushSender.Notification; cleared: boolean }>()

    const clear = Effect.fnUntraced(function* (ids: ReadonlyArray<string>, time: number) {
      if (ids.length === 0) return
      for (const entry of hooking) {
        if (ids.includes(entry.notification.id)) entry.cleared = true
      }
      yield* sender.clear(ids, time)
    })

    const clearSession = Effect.fnUntraced(function* (sessionID: string, time: number) {
      for (const entry of hooking) {
        if (entry.notification.sessionID === sessionID) entry.cleared = true
      }
      yield* sender.clearSession(sessionID, time)
    })

    // A reload can replace the Location during retries. Only borrow it while its delivery hooks run.
    const report = (session: Session.Info, result: PushDelivery) =>
      Effect.scoped(
        Effect.gen(function* () {
          const current = yield* locations.contextEffectOption(session.location)
          if (Option.isNone(current)) return
          const active = Context.get(current.value, PluginHooks.Service)
          yield* active.trigger("push", "delivery", result)
        }),
      ).pipe(Effect.ignoreCause({ log: "Warn", message: "Failed to report push delivery" }))

    const noDevices = (session: Session.Info, type: PushDelivery["type"], id: string, time: number) =>
      report(session, {
        id,
        type,
        time,
        sessionID: session.id,
        directory: session.location.directory,
        status: "skipped",
        reason: "no-devices",
      }).pipe(Effect.forkIn(scope), Effect.asVoid)

    // Lets the push hooks of the session's Location edit or drop the notification, when that Location is running, then
    // sends it. A hook runs on its own fiber, so a slow one doesn't hold up other notifications, and keeps the Location
    // borrowed until it returns, like any other hook. A clear that comes while the hook runs stops the send. Without a
    // hook the send stays inline, so a clear that follows still finds what was sent.
    const sendThroughHooks = Effect.fnUntraced(function* (
      session: Session.Info,
      fields: Omit<PushSender.Notification, "sessionID" | "directory" | "title">,
    ) {
      const notification: PushSender.Notification = {
        ...fields,
        sessionID: session.id,
        directory: session.location.directory,
        title: session.title || "OpenCode",
      }
      const borrow = yield* Scope.make()
      const services = yield* locations.contextEffectOption(session.location).pipe(
        Scope.provide(borrow),
        // A Location rebuilding after a reload fails here if the new boot fails; send as if it weren't running.
        Effect.catchCause(() => Effect.succeedNone),
      )
      const hooks = Option.map(services, (services) => Context.get(services, PluginHooks.Service))
      if (Option.isNone(hooks)) {
        yield* Scope.close(borrow, Exit.void)
        return yield* sender.send(notification)
      }
      const delivery = (result: PushDelivery) => report(session, result)
      if (!(yield* hooks.value.has("push", "send"))) {
        yield* Scope.close(borrow, Exit.void)
        return yield* sender.send(notification, { report: delivery })
      }
      const entry = { notification, cleared: false }
      hooking.add(entry)
      yield* hooks.value.trigger("push", "send", { ...notification, skip: false }).pipe(
        Scope.use(borrow),
        // Only these fields are the hook's to change; whatever it writes to the others is ignored.
        Effect.flatMap((event) =>
          sender.send(
            {
              ...notification,
              title: event.title,
              body: event.body,
              attention: event.attention,
              data: event.data,
            },
            {
              report: delivery,
              skip: entry.cleared ? "cleared" : event.skip ? "hook" : undefined,
            },
          ),
        ),
        Effect.ignoreCause({ log: "Warn", message: "Failed to notify phones" }),
        Effect.ensuring(Effect.sync(() => hooking.delete(entry))),
        Effect.forkIn(scope),
      )
    })

    const topLevel = Effect.fn("PushWatcher.topLevel")(function* (sessionID: Session.ID) {
      let session = yield* sessions.get(sessionID)
      while (session.parentID) session = yield* sessions.get(session.parentID)
      return session
    })

    const finished = Effect.fn("PushWatcher.finished")(function* (
      sessionID: Session.ID,
      outcome: keyof typeof bodies,
      ran: boolean,
      time: number,
      idleMessageID: SessionMessage.ID,
      error?: SessionError.Error,
    ) {
      const session = yield* sessions.get(sessionID)
      // A session archived before its turn ends (`opencode run --archived`) has no later archive event to clear this.
      if (session.parentID || session.time.archived) return
      // A running subagent's report starts another turn, so this one isn't the last. Running shells don't hold the
      // push, or a session with a dev server running would never send one.
      const running = yield* SessionBackground.outstanding(
        jobs,
        { get: (id) => sessions.get(id).pipe(Effect.option, Effect.map(Option.getOrUndefined)) },
        sessionID,
        yield* sessions.active,
      )
      if (outcome === "succeeded" && running.some((job) => job.kind === "subagent" && job.sessionID === sessionID))
        return
      if (!(yield* list.hasDevices())) return yield* noDevices(session, "turn", sessionID, time)
      const background: Record<string, number> = {}
      for (const job of running) {
        background[job.kind] = (background[job.kind] ?? 0) + 1
      }
      // The newest assistant message is the turn's last step, so only read it when this turn ran one.
      const [last] = ran ? yield* sessions.messages({ sessionID, type: "assistant", order: "desc", limit: 1 }) : []
      const text = Array.from(
        (last?.type === "assistant" ? last.content : [])
          .flatMap((part) => (part.type === "text" ? [part.text] : []))
          .join("\n")
          .trim(),
      )
        .slice(-500)
        .join("")
      yield* sendThroughHooks(session, {
        id: sessionID,
        type: "turn",
        time,
        body: bodies[outcome],
        data: {
          outcome,
          ...(last && { messageID: last.id }),
          idleMessageID,
          ...(text && { text }),
          ...(error && {
            error: {
              type: error.type,
              message: error.message || undefined,
              status: error.status,
              retryAfterMs: error.retryAfterMs,
            },
          }),
          ...(running.length > 0 && { background }),
        },
        attention: false,
      })
    })

    const question = Effect.fn("PushWatcher.question")(function* (form: Form.Info, time: number) {
      const kind = form.metadata?.kind
      if (kind !== "question") return
      const sessionID = Schema.decodeUnknownOption(Session.ID)(form.sessionID)
      if (Option.isNone(sessionID)) return
      const session = yield* topLevel(sessionID.value)
      if (!(yield* list.hasDevices())) return yield* noDevices(session, "form", form.id, time)
      const field = form.fields[0]
      const choices = field.type === "string" || field.type === "multiselect" ? field : undefined
      const options = choices?.options ?? []
      const tool = Schema.decodeUnknownOption(Tool)(form.metadata?.tool)
      yield* sendThroughHooks(session, {
        id: form.id,
        type: "form",
        time,
        body: field.description || field.title || form.title,
        // The top-level session is the one to open and the one bells apply to; the form belongs to this one.
        data: {
          formID: form.id,
          replySessionID: sessionID.value,
          kind,
          fieldCount: form.fields.length,
          ...(choices && form.fields.length === 1 && { inlineReply: true }),
          ...(Option.isSome(tool) && { source: { type: "tool", ...tool.value } }),
          fields: [
            {
              key: field.key,
              type: field.type,
              ...(field.title && { title: field.title }),
              ...(field.description && { description: field.description }),
              ...(choices?.custom && { custom: true }),
              ...(options.length > 0 && {
                options: options.map((option) => ({
                  label: option.label,
                  ...(option.value !== option.label && { value: option.value }),
                  ...(option.description && { description: option.description }),
                })),
              }),
            },
          ],
        },
        attention: true,
      })
    })

    const permission = Effect.fn("PushWatcher.permission")(function* (request: Permission.Request, time: number) {
      const session = yield* topLevel(request.sessionID)
      if (!(yield* list.hasDevices())) return yield* noDevices(session, "permission", request.id, time)
      asking.set(request.sessionID, (asking.get(request.sessionID) ?? new Set()).add(request.id))
      yield* sendThroughHooks(session, {
        id: request.id,
        type: "permission",
        time,
        body: `Needs permission: ${request.action}`,
        // A reply has to name the session that asked, which may be a subagent's.
        data: {
          requestID: request.id,
          replySessionID: request.sessionID,
          action: request.action,
          // Copied, so a hook that edits them in place can't change the pending request.
          resources: [...request.resources],
          ...(request.save?.length && { save: [...request.save] }),
          decisions: request.save?.length ? ["once", "always", "reject"] : ["once", "reject"],
          message: request.message,
          ...(request.source && { source: { ...request.source } }),
        },
        attention: true,
      })
    })

    yield* bus.subscribe([Form.Event.Created, Permission.Event.Asked]).pipe(
      Stream.runForEach((event) => {
        const notify =
          event.type === "form.created"
            ? question(event.data.form, event.created)
            : permission(event.data, event.created)
        return notify.pipe(Effect.ignoreCause({ log: "Warn", message: "Failed to notify phones" }))
      }),
      Effect.forkScoped({ startImmediately: true }),
    )

    // An answer on any client makes the notification stale, and so does a new prompt or a view for a finished turn.
    // A deleted session has nothing left to open, and an archived one has been dealt with.
    yield* bus
      .subscribe([
        Permission.Event.Replied,
        Form.Event.Replied,
        Form.Event.Cancelled,
        SessionEvent.InboxEnqueued,
        SessionEvent.Viewed,
        SessionEvent.Deleted,
        SessionEvent.Archived,
      ])
      .pipe(
        Stream.runForEach((event) => {
          if (event.type === "session.archived") return clearSession(event.data.sessionID, event.created)
          if (event.type === "session.deleted") {
            stepped.delete(event.data.sessionID)
            asking.delete(event.data.sessionID)
            return clearSession(event.data.sessionID, event.created)
          }
          if (event.type === "permission.replied") {
            asking.get(event.data.sessionID)?.delete(event.data.requestID)
            return clear([event.data.requestID], event.created)
          }
          if (event.type === "session.viewed") {
            if (event.created - event.data.idle < viewedAfter) return Effect.void
            return clear([event.data.sessionID], event.created)
          }
          if (event.type !== "session.inbox.enqueued") return clear([event.data.id], event.created)
          if (event.data.item.type !== "user") return Effect.void
          return clear([event.data.sessionID], event.created)
        }),
        Effect.forkScoped({ startImmediately: true }),
      )

    // A busy period without a model step (a move, a revert, a manual compaction) is not a finished turn.
    yield* bus
      .subscribe([
        SessionEvent.Step.Started,
        SessionEvent.Execution.Succeeded,
        SessionEvent.Execution.Failed,
        SessionEvent.Execution.Interrupted,
      ])
      .pipe(
        Stream.runForEach((event) => {
          const sessionID = event.data.sessionID
          if (event.type === "session.step.started") {
            stepped.add(sessionID)
            return Effect.void
          }
          const ran = stepped.delete(sessionID)
          const unanswered = Array.from(asking.get(sessionID) ?? [])
          asking.delete(sessionID)
          if (event.type === "session.execution.interrupted") return clear(unanswered, event.created)
          if (event.type === "session.execution.succeeded" && !ran) return clear(unanswered, event.created)
          const outcome = event.type === "session.execution.succeeded" ? "succeeded" : "failed"
          const error = event.type === "session.execution.failed" ? event.data.error : undefined
          return clear(unanswered, event.created).pipe(
            Effect.andThen(
              finished(sessionID, outcome, ran, event.created, SessionMessage.ID.fromEvent(event.id), error),
            ),
            Effect.ignoreCause({ log: "Warn", message: "Failed to notify phones" }),
          )
        }),
        Effect.forkScoped({ startImmediately: true }),
      )
  }),
)

export const node = makeGlobalNode({
  name: "push-watcher",
  layer,
  deps: [Bus.node, Job.node, LocationServiceMap.node, PushList.node, PushSender.node, Session.node],
})
