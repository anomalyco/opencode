import { assert, choice, host, test, type Choice, type HostCtx } from "@anomaly/tear/mbt"
import { ChatCompletions } from "@opencode/ai/apis"
import { AIError, type LLMRequest } from "@opencode/ai/effect"
import { TestLLM } from "@opencode/ai/testing"
import { Agent } from "@opencode/core/agent"
import { BlobStore } from "@opencode/core/blob-store"
import { Bus } from "@opencode/core/bus"
import { CodeModeRepl } from "@opencode/core/codemode/repl"
import { Config } from "@opencode/core/config"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNodePlatform } from "@opencode/core/effect/app-node-platform"
import { LocationWatcher } from "@opencode/core/filesystem/location-watcher"
import { Instance } from "@opencode/core/instance/service"
import { InstructionDiscovery } from "@opencode/core/instruction-discovery"
import { Instructions } from "@opencode/core/instructions/index"
import { Job } from "@opencode/core/job"
import { Location } from "@opencode/core/location"
import { LocationActivity } from "@opencode/core/location-activity"
import { LocationServiceMap } from "@opencode/core/location-services"
import { Mcp } from "@opencode/core/mcp/index"
import { Model } from "@opencode/core/model"
import { PermissionSaved } from "@opencode/core/permission/saved"
import { Plugin } from "@opencode/core/plugin"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { PluginSupervisor } from "@opencode/core/plugin/supervisor"
import { Provider } from "@opencode/core/provider"
import { ReferenceInstructions } from "@opencode/core/reference/instructions"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionEnvironment } from "@opencode/core/session/environment"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionRestart } from "@opencode/core/session/execution/restart"
import { SessionInbox } from "@opencode/core/session/inbox"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionModelTransport } from "@opencode/core/session/model-transport"
import { SessionMove } from "@opencode/core/session/move"
import { SessionProjector } from "@opencode/core/session/projector"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { SessionSchema } from "@opencode/core/session/schema"
import { SessionInboxTable } from "@opencode/core/session/sql"
import { SessionStore } from "@opencode/core/session/store"
import { SkillInstructions } from "@opencode/core/skill/instructions"
import { Snapshot } from "@opencode/core/snapshot"
import { Tool } from "@opencode/core/tool"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { asc, eq } from "drizzle-orm"
import { Context, Deferred, Effect, Layer, Schema, Stream } from "effect"
import { FetchHttpClient } from "effect/http"
import { languageModel } from "../../ai/test/lib/model"
import { offlineModels } from "../test/fixture/models"
import { refuseNetwork } from "../test/lib/effect"
import { baseReplacements, openCoreApp, type CoreApp, type CoreAppCtx } from "./harness"
import sessionHistorySimple, {
  isSessionHistoryAction,
  sessionHistoryAct,
  sessionHistoryCheck,
  sessionHistoryChoices,
  sessionHistoryObserve,
  sessionHistoryReply,
  sessionHistoryState,
  shErrorTag,
  type SessionHistoryAction,
  type SessionHistoryServices,
  type SessionHistorySnap,
  type SessionHistoryState,
} from "./session-history.simple.tear"

export const SE_SLOTS = [0, 1] as const
export type SeSlot = (typeof SE_SLOTS)[number]
export const SE_DIR = "se-dir-0"
export const seSessionId = (slot: SeSlot): SessionSchema.ID => SessionSchema.ID.make(`ses_se_${slot}`)
export const seUnknownId = (): SessionSchema.ID => SessionSchema.ID.make("ses_se_unknown")
export const seRef = (app: { readonly dir: (name: string) => string }): Location.Ref =>
  Location.Ref.make({ directory: AbsolutePath.make(app.dir(SE_DIR)) })
export type SessionExecutionServices = SessionHistoryServices | SessionExecution.Service | SessionRestart.Service
export type SeLlmOutcome = "ok" | "retryableThenOk" | "authError" | "nonRetryableError" | "toolThenText" | "hang"
export interface MidRunSteer {
  readonly sessionID: SessionSchema.ID
  readonly id: SessionMessage.ID
  readonly text: string
}
export interface SeLlmControl {
  outcome: SeLlmOutcome
  hangEntered: Deferred.Deferred<void> | undefined
  midRunSteer: MidRunSteer | undefined
  midRunSteerAdmitted: boolean
  toolCalls: number
  retryHooks: number
  admitSteer: ((sessionID: SessionSchema.ID, id: SessionMessage.ID, text: string) => Promise<void>) | undefined
  setOutcome: (outcome: SeLlmOutcome) => void
  setResponder: (fn: ((req: LLMRequest) => TestLLM.Response) | undefined) => void
  respond: (req: LLMRequest) => TestLLM.Response
  withLock: <A>(fn: () => Promise<A>) => Promise<A>
}

const seHttp = (status: number) => ({ url: "https://api.openai.com/v1/chat/completions", status, headers: {} })
export function createSeLlmControl(): SeLlmControl {
  let retryArmed = false,
    toolArmed = false,
    toolSeq = 0,
    lock = Promise.resolve()
  let custom: ((req: LLMRequest) => TestLLM.Response) | undefined
  const ctrl: SeLlmControl = {
    outcome: "ok",
    hangEntered: undefined,
    midRunSteer: undefined,
    midRunSteerAdmitted: false,
    toolCalls: 0,
    retryHooks: 0,
    admitSteer: undefined,
    setOutcome(o) {
      ctrl.outcome = o
      retryArmed = o === "retryableThenOk"
      toolArmed = o === "toolThenText"
    },
    setResponder(fn) {
      custom = fn
    },
    respond(req) {
      if (custom) return custom(req)
      if (ctrl.outcome === "hang")
        return Stream.unwrap(
          Effect.gen(function* () {
            if (ctrl.hangEntered) yield* Deferred.succeed(ctrl.hangEntered, undefined).pipe(Effect.ignore)
            return Stream.never
          }),
        )
      if (ctrl.outcome === "retryableThenOk")
        return retryArmed
          ? ((retryArmed = false),
            Stream.fail(
              new AIError({ reason: new AIError.RateLimit({ message: "429", retryAfterMs: 1, http: seHttp(429) }) }),
            ))
          : TestLLM.text("se-retried-ok", "se-retried-ok")
      if (ctrl.outcome === "authError")
        return Stream.fail(new AIError({ reason: new AIError.Authentication({ message: "401", http: seHttp(401) }) }))
      if (ctrl.outcome === "nonRetryableError")
        return Stream.fail(new AIError({ reason: new AIError.InvalidRequest({ message: "400", http: seHttp(400) }) }))
      if (ctrl.outcome === "toolThenText")
        return toolArmed
          ? ((toolArmed = false),
            (toolSeq += 1),
            TestLLM.toolCall(`se-call-${toolSeq}`, "se_ping", { tag: `ping-${toolSeq}` }))
          : TestLLM.text("se-tool-done", "se-tool-done")
      return TestLLM.text("se-ok", "se-reply")
    },
    async withLock<A>(fn: () => Promise<A>): Promise<A> {
      const prev = lock
      let release!: () => void
      lock = new Promise<void>((r) => {
        release = r
      })
      await prev
      try {
        return await fn()
      } finally {
        release()
      }
    },
  }
  return ctrl
}

const seModel = languageModel({
  id: "se-model",
  provider: "fake",
  api: ChatCompletions.with({ baseURL: "https://api.openai.com/v1", metadataKey: "openai" }),
})
const llmByApp = new WeakMap<object, SeLlmControl>()
export function getSeLlm(app: CoreApp<SessionExecutionServices>): SeLlmControl {
  const found = llmByApp.get(app)
  if (!found) throw new Error("Missing SeLlmControl for app")
  return found
}

export function buildSessionExecutionLayer(
  ctx: CoreAppCtx,
  llm: SeLlmControl,
  extraReplacements: LayerNode.Replacements = [],
): Layer.Layer<SessionExecutionServices> {
  const aiLayer = TestLLM.layer({ fallback: TestLLM.text("se-ok", "se-reply") }).pipe(
    Layer.tap((c) => Context.get(c, TestLLM.Test).serve((req) => llm.respond(req))),
  )
  const runnerModels = Layer.mock(SessionRunnerModel.Service)({
    select: () =>
      Effect.succeed({
        info: Model.Info.default(Provider.ID.make(seModel.provider), Model.ID.make(seModel.id)),
        variant: undefined,
      }),
    resolve: () =>
      Effect.succeed(
        SessionRunnerModel.resolved(seModel, {
          capabilities: { tools: true, input: ["text"], output: ["text"] },
          cost: [],
          limit: { context: 200_000, output: 32_000 },
        }),
      ),
  })
  const mcpStub = Layer.mock(Mcp.Service, {
    tools: () => Effect.succeed([]),
    instructions: () => Effect.succeed([]),
    awaitStartup: () => Effect.void,
    skills: () => Effect.succeed([]),
    prompts: () => Effect.succeed([]),
  })
  const transportStub = Layer.succeed(
    SessionModelTransport.Service,
    SessionModelTransport.Service.of({
      context: () => Context.empty(),
      close: () => Effect.void,
      closeAll: Effect.void,
    }),
  )
  const watcher = makeLocationNode({
    service: LocationWatcher.Service,
    layer: Layer.effect(
      LocationWatcher.Service,
      Effect.gen(function* () {
        yield* (yield* Agent.Service).transform((ed) => {
          ed.update(Agent.ID.make("build"), (a) => {
            a.mode = "primary"
            a.permissions.push({ action: "se_ping", resource: "*", effect: "allow" })
          })
        })
        yield* (yield* Tool.Service).transform((ed) => {
          ed.add({
            name: "se_ping",
            description: "Deterministic ping tool",
            input: Schema.Struct({ tag: Schema.String }),
            output: Schema.Struct({ ok: Schema.Boolean, tag: Schema.String }),
            options: { codemode: false },
            execute: ({ tag }, tctx) =>
              Effect.gen(function* () {
                llm.toolCalls += 1
                const steer = llm.midRunSteer
                if (steer && steer.sessionID === tctx.sessionID && llm.admitSteer) {
                  llm.midRunSteer = undefined
                  yield* Effect.promise(() => llm.admitSteer!(steer.sessionID, steer.id, steer.text))
                  llm.midRunSteerAdmitted = true
                }
                return { output: { ok: true, tag } }
              }),
          })
        })
        yield* (yield* PluginHooks.Service).register("session", "retry", (ev) => {
          llm.retryHooks += 1
          ev.decision = ev.attempt > 2 ? { retry: false } : ev.decision.retry ? { retry: true, delay: 1 } : ev.decision
          return Effect.void
        })
        return LocationWatcher.Service.of({})
      }),
    ),
    deps: [Agent.node, Tool.node, PluginHooks.node],
  })
  return AppNodeBuilder.build(
    LayerNode.group([
      Database.node,
      Bus.node,
      BlobStore.node,
      LocationServiceMap.node,
      Instance.node,
      SessionStore.node,
      SessionProjector.node,
      SessionInbox.node,
      SessionMove.node,
      Session.node,
      PermissionSaved.node,
      Job.node,
      SessionExecution.node,
      SessionRestart.node,
      LocationActivity.node,
      CodeModeRepl.node,
      SessionEnvironment.node,
    ]),
    [
      ...baseReplacements(ctx),
      offlineModels,
      LayerNodePlatform.aiClient.replace(aiLayer),
      SessionRunnerModel.node.replace(runnerModels),
      SessionModelTransport.node.replace(transportStub),
      Snapshot.node.replace(Snapshot.noopLayer),
      Mcp.node.replace(mcpStub),
      SkillInstructions.node.replace(
        Layer.mock(SkillInstructions.Service, { load: () => Effect.succeed(Instructions.empty) }),
      ),
      ReferenceInstructions.node.replace(
        Layer.mock(ReferenceInstructions.Service, { load: () => Effect.succeed(Instructions.empty) }),
      ),
      Config.node.replace(Config.testLayer()),
      InstructionDiscovery.node.replace(InstructionDiscovery.configured({ project: false, global: false })),
      PluginSupervisor.node.replace(Layer.empty),
      Plugin.node.replace(Layer.mock(Plugin.Service, { awaitActivation: Effect.void })),
      LocationWatcher.node.replace(watcher),
      ...extraReplacements,
    ],
  ).pipe(
    Layer.provideMerge(Layer.succeed(FetchHttpClient.Fetch, refuseNetwork([]))),
  ) as Layer.Layer<SessionExecutionServices>
}

export async function openSessionExecutionApp(
  prefix = "session-execution",
  llm = createSeLlmControl(),
): Promise<CoreApp<SessionExecutionServices>> {
  const app = await openCoreApp({ prefix, buildLayer: (ctx) => buildSessionExecutionLayer(ctx, llm) })
  llmByApp.set(app, llm)
  llm.admitSteer = async (sessionID, id, text) => {
    await app.run(
      Session.Service.use((s) => s.prompt({ sessionID, id, text, delivery: "steer", resume: false })).pipe(
        Effect.asVoid,
      ),
    )
  }
  return app
}

export type SessionExecutionAction =
  | SessionHistoryAction
  | { readonly op: "se:create"; readonly slot: SeSlot }
  | {
      readonly op: "se:admit"
      readonly slot: SeSlot
      readonly delivery: SessionInbox.Delivery
      readonly dupId?: string
    }
  | { readonly op: "se:cancel"; readonly slot: SeSlot; readonly inboxId: string }
  | {
      readonly op: "se:mode"
      readonly slot: SeSlot
      readonly inboxId: string
      readonly delivery: SessionInbox.Delivery
    }
  | { readonly op: "se:resume"; readonly slot: SeSlot }
  | { readonly op: "se:interrupt"; readonly target: SeSlot | "unknown" }

const SE_OPS = new Set(["se:create", "se:admit", "se:cancel", "se:mode", "se:resume", "se:interrupt"])
export const isSessionExecutionAction = (action: { readonly op: string }): action is SessionExecutionAction =>
  isSessionHistoryAction(action) || SE_OPS.has(action.op)
export interface SessionExecutionState extends SessionHistoryState {
  seOriginalText: Record<string, string>
  seCancelled: Record<string, true>
}
export interface SeInboxSnap {
  readonly id: string
  readonly delivery: string
  readonly enqueuedSeq: number
}
export interface SeSessionSnap {
  readonly exists: boolean
  readonly active: boolean
  readonly claimed: boolean
  readonly inboxRows: SeInboxSnap[]
  readonly userMessages: { readonly id: string; readonly text: string }[]
  readonly assistantCount: number
  readonly restartNotices: number
}
export interface SessionExecutionSnap extends SessionHistorySnap {
  readonly seSessions: Record<string, SeSessionSnap>
}
export const sessionExecutionState = (): SessionExecutionState => ({
  ...sessionHistoryState(),
  seOriginalText: {},
  seCancelled: {},
})

export async function sessionExecutionAct(
  app: CoreApp<SessionExecutionServices>,
  action: SessionExecutionAction,
): Promise<unknown> {
  const llm = getSeLlm(app)
  if (action.op === "core:restart")
    return llm.withLock(async () => {
      llm.setOutcome("ok")
      return sessionHistoryAct(app, action)
    })
  if (!SE_OPS.has(action.op)) return sessionHistoryAct(app, action as SessionHistoryAction)
  if (action.op === "se:create")
    return app.run(
      Session.Service.use((s) =>
        s
          .create({ id: seSessionId(action.slot), location: seRef(app), title: app.nextId(`se_t${action.slot}`) })
          .pipe(Effect.map((info) => ({ op: action.op, slot: action.slot, id: info.id }))),
      ),
    )
  if (action.op === "se:admit") {
    const inboxId = action.dupId ?? app.nextId(`msg_se_${action.slot}`),
      text = action.dupId ? `dup-${app.nextId("txt")}` : app.nextId(`se_txt_${action.slot}`)
    return app.run(
      Session.Service.use((s) =>
        Effect.result(
          s.prompt({
            sessionID: seSessionId(action.slot),
            id: SessionMessage.ID.make(inboxId),
            text,
            delivery: action.delivery,
            resume: false,
          }),
        ).pipe(
          Effect.map((res) => ({
            op: action.op,
            slot: action.slot,
            inboxId,
            text,
            dup: action.dupId !== undefined,
            ok: res._tag === "Success",
            returnedText: res._tag === "Success" && res.success.type === "user" ? res.success.payload.text : null,
            errorTag: res._tag === "Failure" ? shErrorTag(res.failure) : null,
          })),
        ),
      ),
    )
  }
  if (action.op === "se:cancel")
    return app.run(
      Session.Service.use((s) =>
        Effect.result(
          s.cancelInbox({ sessionID: seSessionId(action.slot), inboxID: SessionMessage.ID.make(action.inboxId) }),
        ).pipe(
          Effect.map((res) => ({
            op: action.op,
            slot: action.slot,
            inboxId: action.inboxId,
            ok: res._tag === "Success",
            errorTag: res._tag === "Failure" ? shErrorTag(res.failure) : null,
          })),
        ),
      ),
    )
  if (action.op === "se:mode") {
    const req = { sessionID: seSessionId(action.slot), inboxID: SessionMessage.ID.make(action.inboxId) }
    const run = () =>
      app.run(
        Effect.gen(function* () {
          const s = yield* Session.Service
          const res = yield* Effect.result(action.delivery === "steer" ? s.steerInbox(req) : s.queueInbox(req))
          if (action.delivery === "steer" && res._tag === "Success")
            yield* (yield* SessionExecution.Service).awaitIdle(req.sessionID)
          return {
            op: action.op,
            slot: action.slot,
            inboxId: action.inboxId,
            delivery: action.delivery,
            ok: res._tag === "Success",
            errorTag: res._tag === "Failure" ? shErrorTag(res.failure) : null,
          }
        }),
      )
    if (action.delivery === "steer")
      return llm.withLock(async () => {
        llm.setOutcome("ok")
        return run()
      })
    return run()
  }
  if (action.op === "se:resume") {
    const sessionID = seSessionId(action.slot)
    return llm.withLock(async () => {
      llm.setOutcome("ok")
      return app.run(
        Effect.gen(function* () {
          const res = yield* Effect.result((yield* Session.Service).resume(sessionID))
          yield* (yield* SessionExecution.Service).awaitIdle(sessionID)
          return {
            op: action.op,
            slot: action.slot,
            ok: res._tag === "Success",
            errorTag: res._tag === "Failure" ? shErrorTag(res.failure) : null,
          }
        }),
      )
    })
  }
  if (action.op === "se:interrupt")
    return app.run(
      Session.Service.use((s) =>
        s
          .interrupt(action.target === "unknown" ? seUnknownId() : seSessionId(action.target))
          .pipe(Effect.map((interrupted) => ({ op: action.op, target: action.target, interrupted }))),
      ),
    )
  return sessionHistoryAct(app, action)
}

export async function sessionExecutionObserve(app: CoreApp<SessionExecutionServices>): Promise<SessionExecutionSnap> {
  const base = await sessionHistoryObserve(app)
  const seSessions = await app.run(
    Effect.gen(function* () {
      const store = yield* SessionStore.Service,
        exec = yield* SessionExecution.Service,
        { db } = yield* Database.Service
      const activeSet = yield* exec.active,
        suspendedSet = new Set(yield* store.listSuspended()),
        out: Record<string, SeSessionSnap> = {}
      for (const slot of SE_SLOTS) {
        const id = seSessionId(slot),
          info = yield* store.get(id)
        const inboxRows = yield* db
          .select({
            id: SessionInboxTable.id,
            delivery: SessionInboxTable.delivery,
            enqueuedSeq: SessionInboxTable.enqueued_seq,
          })
          .from(SessionInboxTable)
          .where(eq(SessionInboxTable.session_id, id))
          .orderBy(asc(SessionInboxTable.enqueued_seq))
          .all()
          .pipe(Effect.orDie)
        const msgs = info
          ? yield* store.messages({ sessionID: id, order: "asc" }).pipe(Effect.orElseSucceed(() => []))
          : []
        out[id] = {
          exists: info !== undefined,
          active: activeSet.has(id),
          claimed: suspendedSet.has(id),
          inboxRows,
          userMessages: msgs
            .filter((m): m is SessionMessage.User => m.type === "user")
            .map((m) => ({ id: m.id, text: m.text })),
          assistantCount: msgs.filter((m) => m.type === "assistant").length,
          restartNotices: msgs.filter((m) => m.type === "synthetic" && m.metadata?.notice === "restart").length,
        }
      }
      return out
    }),
  )
  return { ...base, seSessions }
}

export function sessionExecutionChoices(
  state: SessionExecutionState,
  snap: SessionExecutionSnap,
  step: number,
): Choice<SessionExecutionAction>[] {
  const out: Choice<SessionExecutionAction>[] = [
    ...sessionHistoryChoices(state, snap, step),
    choice({ op: "se:interrupt", target: "unknown" }, 1),
  ]
  for (const slot of SE_SLOTS) {
    const s = snap.seSessions[seSessionId(slot)]
    if (!s?.exists) {
      out.push(choice({ op: "se:create", slot }, 5))
      continue
    }
    if (s.inboxRows.length < 4)
      out.push(
        choice({ op: "se:admit", slot, delivery: "steer" }, 4),
        choice({ op: "se:admit", slot, delivery: "queue" }, 4),
      )
    const p = s.inboxRows[0]
    if (p)
      out.push(
        choice({ op: "se:admit", slot, delivery: "steer", dupId: p.id }, 2),
        choice({ op: "se:cancel", slot, inboxId: p.id }, 2),
        choice({ op: "se:mode", slot, inboxId: p.id, delivery: p.delivery === "steer" ? "queue" : "steer" }, 2),
      )
    if (s.userMessages[0]) out.push(choice({ op: "se:admit", slot, delivery: "queue", dupId: s.userMessages[0].id }, 1))
    out.push(
      choice({ op: "se:resume", slot }, s.inboxRows.length > 0 ? 5 : 2),
      choice({ op: "se:interrupt", target: slot }, 1),
    )
  }
  return out
}

export function sessionExecutionReply(state: SessionExecutionState, raw: unknown) {
  const r = raw as Record<string, unknown>,
    op = String(r.op)
  if (!SE_OPS.has(op)) {
    sessionHistoryReply(state, raw)
    return
  }
  if (op === "se:create") {
    assert(r.id === seSessionId(r.slot as SeSlot), "se.create-id", JSON.stringify(r))
    return
  }
  if (op === "se:admit") {
    assert(r.ok === true, "se.admit-ok", JSON.stringify(r))
    const id = String(r.inboxId)
    if (r.dup === true) {
      if (state.seCancelled[id] && r.returnedText === r.text) {
        delete state.seCancelled[id]
        state.seOriginalText[id] = String(r.text)
        return
      }
      if (state.seOriginalText[id] !== undefined)
        assert(
          r.returnedText === state.seOriginalText[id],
          "se.admit-idempotent-text",
          JSON.stringify({ r, expected: state.seOriginalText[id] }),
        )
      return
    }
    if (state.seOriginalText[id] === undefined) state.seOriginalText[id] = String(r.text)
    return
  }
  if (op === "se:cancel") {
    assert(r.ok === true || r.errorTag === "Session.InboxConflictError", "se.cancel-ok-or-conflict", JSON.stringify(r))
    if (r.ok === true) state.seCancelled[String(r.inboxId)] = true
    return
  }
  if (op === "se:mode") {
    assert(r.ok === true || r.errorTag === "Session.InboxConflictError", "se.mode-ok-or-conflict", JSON.stringify(r))
    return
  }
  if (op === "se:resume") {
    assert(r.ok === true, "se.resume-ok", JSON.stringify(r))
    return
  }
  if (r.target === "unknown") assert(r.interrupted === false, "se.interrupt-unknown-noop", JSON.stringify(r))
}

export function sessionExecutionCheck(state: SessionExecutionState, snap: SessionExecutionSnap) {
  sessionHistoryCheck(state, snap)
  for (const slot of SE_SLOTS) {
    const id = seSessionId(slot),
      s = snap.seSessions[id]
    assert(s !== undefined && !s.active && !s.claimed, "se.idle-and-unclaimed", JSON.stringify({ id, s }))
    if (!s) continue
    const inboxIds = new Set(s.inboxRows.map((r) => r.id))
    assert(inboxIds.size === s.inboxRows.length, "se.inbox-unique-ids", JSON.stringify({ id, rows: s.inboxRows }))
    for (let i = 1; i < s.inboxRows.length; i += 1)
      assert(
        s.inboxRows[i]!.enqueuedSeq > s.inboxRows[i - 1]!.enqueuedSeq,
        "se.inbox-seq-monotonic",
        JSON.stringify({ id, rows: s.inboxRows }),
      )
    const userIds = new Set<string>()
    for (const m of s.userMessages) {
      assert(
        !userIds.has(m.id) && !inboxIds.has(m.id) && !state.seCancelled[m.id],
        "se.user-msg-valid",
        JSON.stringify({ id, msgId: m.id }),
      )
      if (state.seOriginalText[m.id] !== undefined)
        assert(
          m.text === state.seOriginalText[m.id],
          "se.delivered-preserves-text",
          JSON.stringify({ id, msgId: m.id, orig: state.seOriginalText[m.id], got: m.text }),
        )
      userIds.add(m.id)
    }
    for (const row of s.inboxRows)
      assert(!state.seCancelled[row.id], "se.cancelled-absent-from-inbox", JSON.stringify({ id, rowId: row.id }))
  }
}

export const sessionExecutionHost = host<
  CoreApp<SessionExecutionServices>,
  SessionExecutionAction,
  unknown,
  SessionExecutionSnap
>({
  open: (_ctx: HostCtx) => openSessionExecutionApp("session-execution"),
  close: (app) => app.close(),
  act: (app, action) => sessionExecutionAct(app, action),
  observe: (app) => sessionExecutionObserve(app),
})

export default test({
  ...sessionHistorySimple,
  id: "session-execution-simple",
  maxSteps: 16,
  hosts: { app: sessionExecutionHost },
  state: sessionExecutionState,
  choices: (w) => sessionExecutionChoices(w.state, w.snapshots.app, w.step),
  act: (w, a) => {
    w.hosts.app.send(a)
  },
  reply: (w, _sent, r) => sessionExecutionReply(w.state, r),
  check: (w) => sessionExecutionCheck(w.state, w.snapshots.app),
})
