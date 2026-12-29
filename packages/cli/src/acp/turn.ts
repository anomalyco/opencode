import type { CancelNotification, PromptRequest, PromptResponse, RequestError } from "@agentclientprotocol/sdk"
import type { OpenCodeClient, OpenCodeEvent } from "@opencode/client/effect"
import type { Session } from "@opencode/schema/session"
import { TokenUsage } from "@opencode/schema/token-usage"
import {
  Cause,
  Context,
  Deferred,
  Duration,
  Effect,
  Exit,
  Fiber,
  FiberMap,
  Option,
  Queue,
  Ref,
  Scope,
  Stream,
} from "effect"
import { ACPActivity } from "./activity"
import type { Capabilities } from "./capabilities"
import { findModel, type ACPCatalog } from "./catalog"
import { ACPChild } from "./child"
import { ACPClient } from "./client"
import { currentModel } from "./config-option"
import { ACPConnection } from "./connection"
import { ACPElicitation } from "./elicitation"
import { ACPError } from "./error"
import { ACPPermission } from "./permission"
import { ACPPrompt } from "./prompt"
import type { ACPSessions, Attached } from "./sessions"
import { ACPTranslate } from "./translate"

export type SteeringRequest = { readonly sessionId: string; readonly prompt: PromptRequest["prompt"] }
export type SteeringResponse =
  | { readonly outcome: "injected" }
  | { readonly outcome: "promptRequired"; readonly reason: "noRunningTurn" }

export interface Interface {
  readonly prompt: (input: PromptRequest, signal: AbortSignal) => Effect.Effect<PromptResponse, ACPError.Failure>
  /** Redirects a running turn; an idle session is left alone so a steer never starts a turn. */
  readonly steer: (input: SteeringRequest) => Effect.Effect<SteeringResponse, ACPError.Failure>
  readonly cancel: (input: CancelNotification) => Effect.Effect<void>
  /** Unlike `cancel`, interrupts an idle session too, since server work can outlive its turn. */
  readonly close: (sessionID: string) => Effect.Effect<void, ACPError.Error | RequestError>
}

/** Core acknowledges an interrupt before its cleanup settles, and its shell tool waits 3s before SIGKILL. */
export const CancelDrainTimeout = Context.Reference<Duration.Input>("@opencode/cli/acp/Turn/CancelDrainTimeout", {
  defaultValue: () => "5 seconds",
})

type Ask = {
  readonly sessionID: string
  tool?: string
  promptID?: string
  readonly settled: Deferred.Deferred<void>
}

type Event = OpenCodeEvent | "prompt" | "replied"

type Subscription = {
  readonly scope: Scope.Closeable
  readonly events: Queue.Queue<Event, unknown>
  readonly askQueue: Queue.Queue<Effect.Effect<void, ACPError.Error | RequestError>>
  readonly asks: Map<string, Ask>
  readonly activity?: ACPActivity.Activity
}

type Turn = {
  readonly ctx: ACPTranslate.TurnContext
  readonly state: Ref.Ref<ACPTranslate.TurnState>
  readonly subscription: Subscription
  readonly cancelled: Deferred.Deferred<void>
}

type Prompt = Turn & {
  // Before delivery and after the terminal event the subscription belongs to the background.
  background?: Turn
}

type Background = {
  readonly state: Ref.Ref<ACPTranslate.TurnState>
  readonly active?: { readonly fiber: Fiber.Fiber<unknown, unknown>; readonly turn: Turn }
}

export const make = Effect.fnUntraced(function* (input: {
  readonly client: OpenCodeClient
  readonly connection: ACPConnection.Interface
  readonly sessions: ACPSessions.Interface
  readonly catalog: ACPCatalog.Interface
  readonly capabilities: Ref.Ref<Capabilities>
}) {
  const scope = yield* Effect.scope
  const drainTimeout = yield* CancelDrainTimeout
  const turns = yield* FiberMap.make<string, PromptResponse, ACPError.Failure>()
  const backgrounds = new WeakMap<Attached, Background>()
  /** Only for clients that asked for turn reports. */
  const activities = new WeakMap<Attached, ACPActivity.Activity>()
  /** Outstanding interrupts of cancels without an open prompt. By session ID, since they outlive an attachment. */
  const interrupts = new Map<string, Deferred.Deferred<void>>()
  const listeners = new Set<Map<string, number>>()
  const seen = new WeakSet<object>()

  const open = Effect.fnUntraced(function* (
    attached: Attached,
    ctx: ACPTranslate.TurnContext,
    state: Ref.Ref<ACPTranslate.TurnState>,
  ) {
    const previous = backgrounds.get(attached)
    if (previous) {
      backgrounds.delete(attached)
      // Let the background consumer finish its current update and drain to the marker.
      // The subscription, its queued events and its ask worker stay alive across prompts.
      if (previous.active) {
        const turn = previous.active.turn
        yield* Queue.offer(turn.subscription.events, "prompt")
        yield* Fiber.await(previous.active.fiber)
        if (turn.subscription.scope.state._tag !== "Closed") {
          return {
            ctx,
            state,
            subscription: turn.subscription,
            cancelled: yield* Deferred.make<void>(),
            background: turn,
          }
        }
      }
      yield* Ref.set(state, inherit(yield* Ref.get(previous.state)))
    }
    // Parented to the service scope; the session scope may already be closed.
    const subscriptionScope = yield* Scope.fork(scope)
    const depth = new Map<string, number>([[attached.id, 0]])
    for (const child of (yield* Ref.get(state)).children.values()) depth.set(child.id, child.depth)
    listeners.add(depth)
    yield* Scope.addFinalizer(
      subscriptionScope,
      Effect.sync(() => listeners.delete(depth)),
    )
    const activity = activities.get(attached)
    if (activity)
      yield* Scope.addFinalizer(
        subscriptionScope,
        ACPActivity.update(input.connection, activity, { working: false }, { status: "interrupted" }),
      )
    const events = yield* Queue.unbounded<Event, unknown>()
    yield* input.client.event.subscribe().pipe(
      // All listeners receive the same event object. Index it once before any consumer can
      // handle a descendant ask, even if the closer listener is still sending tool updates.
      Stream.tap((event) => {
        if (event.type !== "session.created" || !event.data.parentID || seen.has(event)) return Effect.void
        seen.add(event)
        for (const listener of listeners) {
          const parent = listener.get(event.data.parentID)
          if (parent !== undefined) listener.set(event.data.sessionID, parent + 1)
        }
        return Effect.void
      }),
      Stream.runIntoQueue(events),
      Effect.forkIn(subscriptionScope),
    )
    const subscription: Subscription = {
      scope: subscriptionScope,
      events,
      askQueue: yield* Queue.unbounded<Effect.Effect<void, ACPError.Error | RequestError>>(),
      asks: new Map(),
      activity,
    }
    yield* Queue.take(subscription.askQueue).pipe(
      Effect.flatten,
      Effect.catchCause((cause) =>
        Cause.hasInterruptsOnly(cause) ? Effect.void : Effect.logWarning("ACP ask reply failed", cause),
      ),
      Effect.forever,
      Effect.forkIn(subscriptionScope),
    )
    return { ctx, state, subscription, cancelled: yield* Deferred.make<void>(), background: undefined }
  })

  const take = (subscription: Subscription) =>
    Queue.take(subscription.events).pipe(
      Effect.catch((error) =>
        Cause.isDone(error) ? Effect.fail(new ACPError.ServerUnavailableError()) : ACPClient.classify(error),
      ),
    )

  const queueAsk = <A>(
    turn: Turn,
    request: { readonly id: string; readonly sessionID: string; readonly source?: { readonly id: string } },
    ask: Effect.Effect<A, unknown>,
    fallback: A,
    respond: (outcome: A) => Effect.Effect<void, ACPError.Error | RequestError>,
    tool?: string,
  ) =>
    Effect.gen(function* () {
      const settled = yield* Deferred.make<void>()
      // A completed call can still ask from its background job, even during another prompt.
      const root = request.sessionID === turn.ctx.sessionID && (!request.source || tool !== undefined)
      const pending: Ask = {
        sessionID: request.sessionID,
        tool,
        promptID: root ? turn.ctx.start?.id : undefined,
        settled,
      }
      const subscription = turn.subscription
      subscription.asks.set(request.id, pending)
      yield* Queue.offer(
        turn.subscription.askQueue,
        Effect.uninterruptibleMask((restore) =>
          // The race starts racers in order and stops once one is done, so an earlier cancel never starts the ask.
          restore(
            Deferred.await(settled).pipe(
              Effect.as("settled" as const),
              Effect.raceFirst(
                Deferred.await(turn.cancelled).pipe(
                  Effect.flatMap(() => (pending.promptID ? Effect.succeed(fallback) : Effect.never)),
                ),
              ),
              Effect.raceFirst(ask),
            ),
          ).pipe(
            Effect.tapCauseIf(Cause.hasDies, (cause) => Effect.logWarning("ACP ask failed", cause)),
            Effect.catchCause(() => Effect.succeed(fallback)),
            Effect.flatMap((outcome) => (outcome === "settled" ? Effect.void : respond(outcome))),
          ),
        ).pipe(
          Effect.ensuring(
            Effect.sync(() => {
              if (subscription.asks.delete(request.id) && pending.promptID)
                Queue.offerUnsafe(subscription.events, "replied")
            }),
          ),
          Effect.withSpan("cli.acp.turn.ask"),
        ),
      )
    })

  const interpret = (turn: Turn, output: ACPTranslate.Output) => {
    if (output._tag === "PermissionAsk" || output._tag === "FormAsk") {
      // The closest listener projects the tool call. A direct listener has depth zero.
      const child = output.child
      if (child) {
        for (const listener of listeners) {
          const depth = listener.get(child.id)
          if (depth !== undefined && depth < child.depth) return Effect.void
        }
      }
      const request = output._tag === "PermissionAsk" ? output.event.data : output.form
      if (seen.has(request)) return Effect.void
      seen.add(request)
    }
    switch (output._tag) {
      case "SessionUpdate":
        return ACPPermission.withCompletedDiffs(output.update, output.diff, turn.ctx.cwd).pipe(
          Effect.flatMap((update) => input.connection.sessionUpdate({ sessionId: turn.ctx.sessionID, update })),
        )
      case "ChildUpdate":
        return Effect.gen(function* () {
          if (output.update.type !== "update")
            return yield* input.connection.extNotification(ACPChild.UpdateMethod, output.update)
          const update = yield* ACPPermission.withCompletedDiffs(output.update.update, output.diff, turn.ctx.cwd)
          return yield* input.connection.extNotification(ACPChild.UpdateMethod, { ...output.update, update })
        }).pipe(
          Effect.catchCause((cause) =>
            Cause.hasInterruptsOnly(cause) ? Effect.void : Effect.logWarning("ACP child session update failed", cause),
          ),
        )
      case "PermissionAsk": {
        const permission = {
          client: input.client,
          connection: input.connection,
          event: output.event,
          sessionID: output.event.data.sessionID,
          clientSessionID: turn.ctx.sessionID,
          cwd: turn.ctx.cwd,
          tool: output.tool,
          child: output.child,
        }
        return queueAsk(
          turn,
          output.event.data,
          ACPPermission.ask(permission),
          "reject",
          (decision) => ACPPermission.respond(permission, decision),
          output.tool?.id,
        )
      }
      case "FormAsk":
        return Effect.gen(function* () {
          const capabilities = yield* Ref.get(input.capabilities)
          const requestedSchema = ACPElicitation.requestedSchema(output.form, capabilities)
          if (!requestedSchema) return yield* ACPElicitation.cancelUnshown(input.client, output.form)
          const elicitation = {
            client: input.client,
            connection: input.connection,
            form: output.form,
            requestedSchema,
            clientSessionID: turn.ctx.sessionID,
            child: output.child,
            toolCallSent: !output.child || ACPTranslate.projectChild(turn.ctx, output.child),
          }
          yield* queueAsk(turn, output.form, ACPElicitation.ask(elicitation), "cancel", (outcome) =>
            ACPElicitation.respond(elicitation, outcome),
          )
        })
      case "AskSettled":
        return withdraw(turn.subscription, output.id)
    }
  }

  const withdraw = Effect.fnUntraced(function* (subscription: Subscription, id: string) {
    const ask = subscription.asks.get(id)
    if (!ask) return
    subscription.asks.delete(id)
    yield* Deferred.succeed(ask.settled, undefined)
  })

  const advance = Effect.fnUntraced(function* (turn: Turn, event: OpenCodeEvent) {
    if (turn.subscription.activity) yield* ACPActivity.observe(input.connection, turn.subscription.activity, event)
    // A script can move to the background while one of its permissions is still pending.
    if (event.type === "session.tool.success" && typeof event.data.metadata?.jobID === "string") {
      for (const ask of turn.subscription.asks.values()) {
        if (ask.sessionID !== event.data.sessionID || ask.tool !== event.data.id) continue
        ask.tool = undefined
        ask.promptID = undefined
      }
    }
    // Permission.assert silently removes interrupted tool requests. Other sessions can still be running.
    if (event.type === "session.execution.interrupted") {
      for (const [id, ask] of turn.subscription.asks) {
        if (!ask.tool || ask.sessionID !== event.data.sessionID) continue
        yield* withdraw(turn.subscription, id)
        yield* Ref.update(turn.state, (state) => {
          const asks = new Set(state.asks)
          asks.delete(id)
          return { ...state, asks }
        })
      }
    }
    const folded = yield* Ref.modify(turn.state, (current) => {
      const next = ACPTranslate.fold(current, event, turn.ctx)
      return [next, next.state]
    })
    yield* Effect.forEach(folded.outputs, (output) => interpret(turn, output), { discard: true })
    return folded
  })

  const backgroundTurn = Effect.fnUntraced(function* (turn: Turn) {
    return {
      ctx: { ...turn.ctx, start: undefined },
      state: yield* Ref.make({ ...(yield* Ref.get(turn.state)), started: false }),
      subscription: turn.subscription,
      cancelled: yield* Deferred.make<void>(),
    }
  })

  const consume = Effect.fnUntraced(function* (turn: Prompt) {
    while (true) {
      const event = yield* take(turn.subscription)
      if (typeof event === "string") continue
      // An idle session can wake even after we submit a prompt, up to its matching delivery.
      if (turn.background) {
        if (
          event.type !== "session.inbox.delivered" ||
          event.data.sessionID !== turn.ctx.sessionID ||
          event.data.inboxID !== turn.ctx.start?.id
        ) {
          yield* advance(turn.background, event)
          continue
        }
        yield* Ref.set(turn.state, inherit(yield* Ref.get(turn.background.state)))
        turn.background = undefined
      }
      const folded = yield* advance(turn, event)
      if (!folded.terminal) continue
      // Keep reading settlements even when a foreground reply is queued behind a child's dialog.
      turn.background = yield* backgroundTurn(turn)
      while ([...turn.subscription.asks.values()].some((ask) => ask.promptID === turn.ctx.start?.id)) {
        const next = yield* take(turn.subscription)
        if (typeof next !== "string") yield* advance(turn.background, next)
      }
      return folded.terminal
    }
  })

  const followBackground = Effect.fnUntraced(function* (turn: Turn) {
    // Keep consuming replies that settle outstanding child asks, even when the parent goes idle.
    while (true) {
      const event = yield* take(turn.subscription)
      if (event === "prompt") return
      if (event !== "replied") yield* advance(turn, event)
    }
  })

  const submitSynthetic = Effect.fnUntraced(function* (attached: Attached, prompt: ACPPrompt.Prepared) {
    const sessionID = attached.id
    if (prompt.synthetic.length > 0) {
      yield* input.client.session
        .synthetic({
          sessionID,
          text: prompt.synthetic.join("\n\n"),
          description: "ACP embedded context",
          delivery: "steer",
          resume: false,
        })
        .pipe(Effect.catch(ACPClient.classify))
    }
  })

  const submit = Effect.fnUntraced(function* (attached: Attached, prompt: ACPPrompt.Prepared) {
    const sessionID = attached.id
    yield* submitSynthetic(attached, prompt)
    if (prompt.start.type === "compaction") {
      yield* input.client.session.compact({ sessionID, id: prompt.start.id }).pipe(Effect.catch(ACPClient.classify))
      return
    }
    const command = prompt.command
    if (command) {
      yield* input.client.session
        .command({
          sessionID,
          name: command.name,
          text: prompt.slash?.args ?? "",
          files: prompt.files,
          delivery: "steer",
        })
        .pipe(Effect.catch(ACPClient.classify))
      return
    }
    yield* input.client.session
      .prompt({
        sessionID,
        id: prompt.start.id,
        text: prompt.text,
        files: prompt.files,
        ...(prompt.skills.length > 0 ? { skills: prompt.skills } : {}),
        delivery: "steer",
      })
      .pipe(Effect.catch(ACPClient.classify))
  })

  const interrupt = (sessionID: Session.ID) =>
    input.client.session
      .interrupt({ sessionID })
      .pipe(
        Effect.catchCause((cause) =>
          Cause.hasInterruptsOnly(cause) ? Effect.void : Effect.logWarning("ACP server interrupt failed", cause),
        ),
      )

  const windDown = Effect.fnUntraced(function* (
    turn: Turn,
    events: Fiber.Fiber<ACPTranslate.Terminal, ACPError.Failure>,
  ) {
    yield* Deferred.succeed(turn.cancelled, undefined)
    yield* interrupt(turn.ctx.sessionID)
    if (!(yield* Ref.get(turn.state)).started) return
    if (Option.exists(yield* Fiber.await(events).pipe(Effect.timeoutOption(drainTimeout)), Exit.isSuccess)) return
    yield* Fiber.interrupt(events)
    const abandoned = ACPTranslate.abandon(yield* Ref.get(turn.state), turn.ctx)
    yield* Ref.set(turn.state, abandoned.state)
    yield* Effect.forEach(abandoned.outputs, (output) => interpret(turn, output), { discard: true }).pipe(Effect.ignore)
  })

  const execute = (attached: Attached, prompt: ACPPrompt.Prepared, turn: Prompt) =>
    Effect.gen(function* () {
      // The feed opens with `server.connected`, so every event the submission causes comes after it.
      if (!turn.background) {
        const connected = yield* take(turn.subscription)
        if (typeof connected === "string" || connected.type !== "server.connected")
          return yield* Effect.die(new Error("expected server.connected"))
      }
      const events = yield* consume(turn).pipe(Effect.forkScoped)
      return yield* Effect.gen(function* () {
        yield* submit(attached, prompt)
        if (prompt.command) return "succeeded" as const
        return yield* Fiber.join(events)
      }).pipe(Effect.onInterrupt(() => windDown(turn, events)))
    }).pipe(Effect.scoped)

  const handoff = Effect.fnUntraced(function* (
    attached: Attached,
    turn: Prompt,
    exit: Exit.Exit<ACPTranslate.Terminal, ACPError.Failure>,
  ) {
    const close = Scope.close(turn.subscription.scope, Exit.void)
    if (!turn.background && Exit.isFailure(exit) && !Cause.hasInterruptsOnly(exit.cause)) return yield* close
    const state = yield* Ref.get(turn.state)
    // A cancelled prompt may already have scheduled work that will wake this session.
    if (!turn.background && Exit.isFailure(exit) && !state.started && !ACPTranslate.pending(state)) {
      if (state.children.size > 0) backgrounds.set(attached, { state: turn.state })
      return yield* close
    }
    const responded = yield* ACPConnection.Responded
    const next = turn.background ?? (yield* backgroundTurn(turn))
    // MCP events and job completions can wake an idle session repeatedly without a known child or shell.
    // Returning normally transfers the subscription to open(); errors and session teardown close it.
    const background = Effect.withFiber((fiber) => {
      backgrounds.set(attached, { state: next.state, active: { turn: next, fiber } })
      return Effect.exit(responded).pipe(Effect.andThen(followBackground(next)), Effect.interruptible)
    }).pipe(
      Effect.onError(() => {
        backgrounds.delete(attached)
        return close
      }),
      Effect.ignore,
      Effect.withSpan("cli.acp.turn.background"),
    )
    yield* input.sessions.fork(attached, background).pipe(Effect.catchTag("ACPSessionNotFoundError", () => close))
  })

  const settle = Effect.fnUntraced(function* (
    attached: Attached,
    current: ACPTranslate.TurnState,
    exit: Exit.Exit<ACPTranslate.Terminal, ACPError.Failure>,
  ) {
    if (Exit.isFailure(exit) && !Cause.hasInterrupts(exit.cause)) return yield* Effect.failCause(exit.cause)
    const terminal = Exit.isSuccess(exit) ? exit.value : "interrupted"
    const failure = terminal === "interrupted" ? undefined : ACPTranslate.failure(current)
    if (failure) return yield* failure
    yield* sendUsageUpdate(attached, current)
    const cancelledWhileSettling = Exit.isFailure(yield* Effect.exit(Effect.interruptible(Effect.void)))
    return ACPTranslate.response(current, attached.id, cancelledWhileSettling ? "interrupted" : terminal)
  })

  const sendUsageUpdate = Effect.fn("cli.acp.turn.usage")(
    function* (attached: Attached, state: ACPTranslate.TurnState) {
      const used = state.usage ? TokenUsage.total(state.usage.last) : 0
      if (!used) return
      const catalog = yield* input.catalog.get(attached.cwd)
      const model = findModel(catalog.models, currentModel(catalog, yield* Ref.get(attached.selection)))
      if (!model?.limit.context) return
      const [info, subagents] = yield* Effect.all(
        [
          input.client.session.get({ sessionID: attached.id }).pipe(Effect.catch(ACPClient.classify)),
          subagentCost(input.client, attached.id),
        ],
        { concurrency: "unbounded" },
      )
      yield* input.connection.sessionUpdate({
        sessionId: attached.id,
        update: {
          sessionUpdate: "usage_update",
          used,
          size: model.limit.context,
          // Subagents record their spend on their own sessions; the session's cost includes them, as the TUI's does.
          cost: { amount: info.cost + subagents, currency: "USD" },
        },
      })
    },
    Effect.catchCause((cause) =>
      Cause.hasInterruptsOnly(cause) ? Effect.void : Effect.logWarning("ACP usage update failed", cause),
    ),
  )

  const trackPrompt = Effect.fnUntraced(function* (attached: Attached) {
    const activity = activities.get(attached) ?? ACPActivity.make(attached.id)
    activities.set(attached, activity)
    yield* ACPActivity.update(input.connection, activity, { prompts: activity.prompts + 1 })
    // Forked before the background consumer waits for the same response, so `running` precedes what that sends.
    yield* Effect.exit(yield* ACPConnection.Responded).pipe(
      Effect.andThen(
        Effect.suspend(() => ACPActivity.update(input.connection, activity, { prompts: activity.prompts - 1 })),
      ),
      (effect) => input.sessions.fork(attached, effect),
      Effect.ignore,
    )
  })

  // Only command submission, prompt execution and the last check in settle are interruptible, so a response follows.
  const run = Effect.fn("cli.acp.turn.run")(function* (params: PromptRequest) {
    const attached = yield* input.sessions.require(params.sessionId)
    if ((yield* Ref.get(input.capabilities)).autonomousTurns) yield* trackPrompt(attached)
    yield* input.sessions.restoreMcp(attached)
    const prompt = yield* ACPPrompt.prepare(yield* input.catalog.get(attached.cwd), params.prompt)
    const stopping = interrupts.get(attached.id)
    if (stopping) {
      // Nothing is submitted yet, so a cancel here has nothing to interrupt.
      const waited = yield* Deferred.await(stopping).pipe(
        Effect.as("succeeded" as const),
        Effect.interruptible,
        Effect.exit,
      )
      if (Exit.isFailure(waited)) return yield* settle(attached, ACPTranslate.initial, waited)
    }
    // Commands don't have a matching inbox delivery. Leave the existing consumer running.
    if (prompt.command && backgrounds.get(attached)?.active) {
      const exit = yield* submit(attached, prompt).pipe(
        Effect.as("succeeded" as const),
        Effect.onInterrupt(() => interrupt(attached.id)),
        Effect.interruptible,
        Effect.exit,
      )
      return yield* settle(attached, ACPTranslate.initial, exit)
    }
    const capabilities = yield* Ref.get(input.capabilities)
    const state = yield* Ref.make(ACPTranslate.initial)
    const exit = yield* Effect.acquireUseRelease(
      open(
        attached,
        {
          sessionID: attached.id,
          cwd: attached.cwd,
          start: prompt.start,
          childUpdates: capabilities.childSessionUpdates,
          compaction: capabilities.compaction,
        },
        state,
      ),
      (turn) => execute(attached, prompt, turn),
      (turn, exit) => handoff(attached, turn, exit),
    ).pipe(Effect.interruptible, Effect.exit)
    return yield* settle(attached, yield* Ref.get(state), exit)
  })

  return {
    prompt: Effect.fnUntraced(function* (params, signal) {
      // Synchronous and before setup, so concurrent prompts cannot both register and an early cancel still applies.
      const turn = yield* Effect.withFiber((fiber) => {
        if (FiberMap.hasUnsafe(turns, params.sessionId)) {
          return Effect.fail(
            new ACPError.ServiceFailureError({
              safeMessage: `Session already has an active ACP prompt: ${params.sessionId}`,
              service: "session",
            }),
          )
        }
        const forked = Effect.runForkWith(fiber.context)(run(params), { uninterruptible: true })
        FiberMap.setUnsafe(turns, params.sessionId, forked)
        return Effect.succeed(forked)
      })
      // A `$/cancel_request` for this prompt cancels its turn like `session/cancel`, rather than failing the request.
      yield* aborted(signal).pipe(Effect.andThen(Fiber.interrupt(turn)), Effect.forkChild)
      return yield* Fiber.join(turn)
    }),
    steer: Effect.fn("cli.acp.turn.steer")(function* (params) {
      const attached = yield* input.sessions.require(params.sessionId)
      const active = yield* input.client.session.active().pipe(Effect.catch(ACPClient.classify))
      if (!(attached.id in active)) return { outcome: "promptRequired", reason: "noRunningTurn" } as const
      const prompt = yield* ACPPrompt.prepare(yield* input.catalog.get(attached.cwd), params.prompt)
      yield* submitSynthetic(attached, prompt)
      // Without resume, a session that went idle after the check keeps the steer queued instead of starting a turn.
      yield* input.client.session
        .prompt({
          sessionID: attached.id,
          id: prompt.start.id,
          text: prompt.text,
          files: prompt.files,
          ...(prompt.skills.length > 0 ? { skills: prompt.skills } : {}),
          delivery: "steer",
          resume: false,
        })
        .pipe(Effect.catch(ACPClient.classify))
      return { outcome: "injected" } as const
    }),
    cancel: Effect.fnUntraced(function* (params) {
      if (FiberMap.hasUnsafe(turns, params.sessionId)) return yield* FiberMap.remove(turns, params.sessionId)
      const attached = yield* input.sessions.require(params.sessionId).pipe(Effect.orElseSucceed(() => undefined))
      const activity = attached && activities.get(attached)
      if (!activity?.working || activity.prompts > 0 || interrupts.has(activity.sessionID)) return
      const stopping = yield* Deferred.make<void>()
      interrupts.set(activity.sessionID, stopping)
      yield* interrupt(activity.sessionID).pipe(
        Effect.ensuring(
          Effect.suspend(() => {
            interrupts.delete(activity.sessionID)
            return Deferred.succeed(stopping, undefined)
          }),
        ),
      )
    }),
    close: Effect.fn("cli.acp.turn.close")(function* (sessionID) {
      if (FiberMap.hasUnsafe(turns, sessionID)) return yield* FiberMap.remove(turns, sessionID)
      yield* ACPClient.decodeSessionID(sessionID).pipe(
        Effect.flatMap((id) => input.client.session.interrupt({ sessionID: id })),
        Effect.catchTag(["ACPInvalidRequestError", "SessionNotFoundError"], () => Effect.void),
        Effect.catch(ACPClient.classify),
      )
    }),
  } satisfies Interface
})

function inherit(state: ACPTranslate.TurnState): ACPTranslate.TurnState {
  return {
    ...ACPTranslate.initial,
    children: state.children,
    openChildren: state.openChildren,
    shells: state.shells,
    asks: state.asks,
    streamed: state.streamed,
    tools: state.tools,
  }
}

function subagentCost(client: OpenCodeClient, sessionID: Session.ID): Effect.Effect<number, ACPError.Error> {
  return Stream.paginate(undefined, (cursor: Session.ListCursor | undefined) =>
    client.session.list(cursor ? { cursor, limit: 100 } : { parentID: sessionID, limit: 100 }).pipe(
      Effect.catch(ACPClient.classify),
      Effect.map((page) => [page.data, Option.fromNullishOr(page.cursor.next)] as const),
    ),
  ).pipe(
    Stream.mapEffect((child) => subagentCost(client, child.id).pipe(Effect.map((cost) => child.cost + cost)), {
      concurrency: 4,
    }),
    Stream.runFold(
      () => 0,
      (total, cost) => total + cost,
    ),
  )
}

function aborted(signal: AbortSignal) {
  return Effect.callback<void>((resume) => {
    if (signal.aborted) return resume(Effect.void)
    const abort = () => resume(Effect.void)
    signal.addEventListener("abort", abort, { once: true })
    return Effect.sync(() => signal.removeEventListener("abort", abort))
  })
}

export * as ACPTurn from "./turn"
