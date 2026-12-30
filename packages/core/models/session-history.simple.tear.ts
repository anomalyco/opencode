import { assert, choice, host, test, type Choice, type HostCtx } from "@anomaly/tear/mbt"
import { ChatCompletions } from "@opencode/ai/apis"
import { TestLLM } from "../../ai/test/lib/testing"
import { Agent } from "@opencode/core/agent"
import { BlobStore } from "@opencode/core/blob-store"
import { Bus } from "@opencode/core/bus"
import { CodeModeRepl } from "@opencode/core/codemode/repl"
import { Config } from "@opencode/core/config"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNodePlatform } from "@opencode/core/effect/app-node-platform"
import { EventTable } from "@opencode/core/event/sql"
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
import { PluginSupervisor } from "@opencode/core/plugin/supervisor"
import { Provider } from "@opencode/core/provider"
import { ReferenceInstructions } from "@opencode/core/reference/instructions"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionEnvironment } from "@opencode/core/session/environment"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionInbox } from "@opencode/core/session/inbox"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionModelTransport } from "@opencode/core/session/model-transport"
import { SessionMove } from "@opencode/core/session/move"
import { SessionProjector } from "@opencode/core/session/projector"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { SessionSchema } from "@opencode/core/session/schema"
import { SessionInboxTable, SessionMessageTable, SessionPartTable, SessionTable } from "@opencode/core/session/sql"
import { SessionStore } from "@opencode/core/session/store"
import { SkillInstructions } from "@opencode/core/skill/instructions"
import { Snapshot } from "@opencode/core/snapshot"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { asc, eq } from "drizzle-orm"
import { Context, Effect, Layer } from "effect"
import { FetchHttpClient } from "effect/http"
import { languageModel } from "../../ai/test/lib/model"
import { offlineModels } from "../test/fixture/models"
import { refuseNetwork } from "../test/lib/effect"
import { baseReplacements, openCoreApp, type CoreApp, type CoreAppCtx } from "./harness"
import locationLifecycleSimple, {
  isLocationLifecycleAction,
  locationLifecycleAct,
  locationLifecycleCheck,
  locationLifecycleChoices,
  locationLifecycleObserve,
  locationLifecycleReply,
  locationLifecycleState,
  type LocationLifecycleAction,
  type LocationLifecycleServices,
  type LocationLifecycleSnap,
  type LocationLifecycleState,
} from "./location-lifecycle.simple.tear"

export const SH_SLOTS = [0, 1, 2] as const
export type ShSlot = (typeof SH_SLOTS)[number]
export const SH_DIRS = ["sh-dir-0", "sh-dir-1"] as const
export type ShDirSlot = (typeof SH_DIRS)[number]
export const shSessionId = (slot: ShSlot): SessionSchema.ID => SessionSchema.ID.make(`ses_sh_${slot}`)
export const shRef = (app: { readonly dir: (name: string) => string }, slot: ShDirSlot): Location.Ref =>
  Location.Ref.make({ directory: AbsolutePath.make(app.dir(slot)) })
export function shDirSlot(app: { readonly dir: (name: string) => string }, directory: string): ShDirSlot | null {
  const target = LocationServiceMap.canonical(Location.Ref.make({ directory: AbsolutePath.make(directory) })).directory
  for (const slot of SH_DIRS) if (LocationServiceMap.canonical(shRef(app, slot)).directory === target) return slot
  return null
}
export const shErrorTag = (err: unknown): string =>
  typeof err === "object" && err !== null && "_tag" in err
    ? String((err as { readonly _tag: unknown })._tag)
    : String(err)

export type SessionHistoryServices =
  | LocationLifecycleServices
  | Session.Service
  | SessionInbox.Service
  | SessionMove.Service
  | CodeModeRepl.Service
  | SessionEnvironment.Service

const shModel = languageModel({
  id: "sh-compaction-model",
  provider: "fake",
  api: ChatCompletions.with({ baseURL: "https://api.openai.com/v1", metadataKey: "openai" }),
})
const buildAgentWatcher = makeLocationNode({
  service: LocationWatcher.Service,
  layer: Layer.effect(
    LocationWatcher.Service,
    Effect.gen(function* () {
      yield* (yield* Agent.Service).transform((ed) => {
        ed.update(Agent.ID.make("build"), (a) => {
          a.mode = "primary"
        })
      })
      return LocationWatcher.Service.of({})
    }),
  ),
  deps: [Agent.node],
})

export function buildSessionHistoryLayer(
  ctx: CoreAppCtx,
  extraReplacements: LayerNode.Replacements = [],
): Layer.Layer<SessionHistoryServices> {
  const llm = TestLLM.layer({ fallback: TestLLM.text("## Objective\n- Deterministic session summary.", "sh-summary") })
  const runnerModels = Layer.mock(SessionRunnerModel.Service)({
    select: () =>
      Effect.succeed({
        info: Model.Info.default(Provider.ID.make(shModel.provider), Model.ID.make(shModel.id)),
        variant: undefined,
      }),
    resolve: () =>
      Effect.succeed(
        SessionRunnerModel.resolved(shModel, {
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
      LocationActivity.node,
      CodeModeRepl.node,
      SessionEnvironment.node,
    ]),
    [
      ...baseReplacements(ctx),
      offlineModels,
      LayerNodePlatform.aiClient.replace(llm),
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
      LocationWatcher.node.replace(buildAgentWatcher),
      ...extraReplacements,
    ],
  ).pipe(
    Layer.provideMerge(Layer.succeed(FetchHttpClient.Fetch, refuseNetwork([]))),
  ) as Layer.Layer<SessionHistoryServices>
}

export type SessionHistoryAction =
  | LocationLifecycleAction
  | { readonly op: "sh:create"; readonly slot: ShSlot }
  | { readonly op: "sh:update"; readonly slot: ShSlot }
  | { readonly op: "sh:prompt"; readonly slot: ShSlot; readonly promote: boolean }
  | { readonly op: "sh:archive"; readonly slot: ShSlot }
  | { readonly op: "sh:unarchive"; readonly slot: ShSlot }
  | { readonly op: "sh:remove"; readonly slot: ShSlot }

const SH_OPS = new Set(["sh:create", "sh:update", "sh:prompt", "sh:archive", "sh:unarchive", "sh:remove"])
export const isSessionHistoryAction = (action: { readonly op: string }): action is SessionHistoryAction =>
  isLocationLifecycleAction(action) || SH_OPS.has(action.op)

export interface SessionHistoryState extends LocationLifecycleState {
  shLive: Partial<Record<ShSlot, true>>
}
export interface ShSessionSnap {
  readonly storePresent: boolean
  readonly storeTitle: string | null
  readonly dirSlot: ShDirSlot | null
  readonly archived: boolean
  readonly revertMsgId: string | null
  readonly tableRowCount: number
  readonly tableTitle: string | null
  readonly userTexts: string[]
  readonly messageSeqs: number[]
  readonly partRowCount: number
  readonly inboxCount: number
  readonly eventSeqs: number[]
  readonly compactions: number
}
export interface SessionHistorySnap extends LocationLifecycleSnap {
  readonly shSessions: Record<string, ShSessionSnap>
}
export const sessionHistoryState = (): SessionHistoryState => ({ ...locationLifecycleState(), shLive: {} })

export async function observeShSession(
  app: CoreApp<SessionHistoryServices>,
  id: SessionSchema.ID,
): Promise<ShSessionSnap> {
  return app.run(
    Effect.gen(function* () {
      const store = yield* SessionStore.Service
      const { db } = yield* Database.Service
      const info = yield* store.get(id)
      const tableRows = yield* db
        .select({ title: SessionTable.title })
        .from(SessionTable)
        .where(eq(SessionTable.id, id))
        .all()
        .pipe(Effect.orDie)
      const msgRows = yield* db
        .select({ seq: SessionMessageTable.seq })
        .from(SessionMessageTable)
        .where(eq(SessionMessageTable.session_id, id))
        .orderBy(asc(SessionMessageTable.seq))
        .all()
        .pipe(Effect.orDie)
      const partRows = yield* db
        .select({ o: SessionPartTable.ordinal })
        .from(SessionPartTable)
        .where(eq(SessionPartTable.session_id, id))
        .all()
        .pipe(Effect.orDie)
      const inboxRows = yield* db
        .select({ id: SessionInboxTable.id })
        .from(SessionInboxTable)
        .where(eq(SessionInboxTable.session_id, id))
        .all()
        .pipe(Effect.orDie)
      const eventRows = yield* db
        .select({ seq: EventTable.seq })
        .from(EventTable)
        .where(eq(EventTable.aggregate_id, id))
        .orderBy(asc(EventTable.seq))
        .all()
        .pipe(Effect.orDie)
      const msgs = info
        ? yield* store.messages({ sessionID: id, order: "asc" }).pipe(Effect.orElseSucceed(() => []))
        : []
      return {
        storePresent: info !== undefined,
        storeTitle: info?.title ?? null,
        dirSlot: info ? shDirSlot(app, info.location.directory) : null,
        archived: info?.time.archived !== undefined,
        revertMsgId: info?.revert?.messageID ?? null,
        tableRowCount: tableRows.length,
        tableTitle: tableRows[0]?.title ?? null,
        userTexts: msgs.filter((m): m is SessionMessage.User => m.type === "user").map((m) => m.text),
        messageSeqs: msgRows.map((r) => r.seq),
        partRowCount: partRows.length,
        inboxCount: inboxRows.length,
        eventSeqs: eventRows.map((r) => r.seq),
        compactions: msgs.filter((m) => m.type === "compaction" && m.status === "completed").length,
      }
    }),
  )
}

export async function sessionHistoryAct(
  app: CoreApp<SessionHistoryServices>,
  action: SessionHistoryAction,
): Promise<unknown> {
  if (isLocationLifecycleAction(action)) return locationLifecycleAct(app, action)
  const sessionID = shSessionId(action.slot)
  return app.run(
    Effect.gen(function* () {
      const sessions = yield* Session.Service
      const store = yield* SessionStore.Service
      if (action.op === "sh:create") {
        const before = yield* store.get(sessionID)
        const title = app.nextId(`sh_t${action.slot}`)
        const info = yield* sessions.create({ id: sessionID, location: shRef(app, "sh-dir-0"), title })
        return {
          op: action.op,
          slot: action.slot,
          id: info.id,
          adopted: before !== undefined,
          reqTitle: title,
          title: info.title ?? null,
          dirSlot: shDirSlot(app, info.location.directory),
        }
      }
      if (action.op === "sh:update") {
        const res = yield* Effect.result(sessions.rename({ sessionID, title: app.nextId(`sh_u${action.slot}`) }))
        return {
          op: action.op,
          slot: action.slot,
          ok: res._tag === "Success",
          errorTag: res._tag === "Failure" ? shErrorTag(res.failure) : null,
        }
      }
      if (action.op === "sh:prompt") {
        const { db } = yield* Database.Service
        const bus = yield* Bus.Service
        const text = app.nextId(`sh_m${action.slot}`)
        const res = yield* Effect.result(
          sessions.prompt({ sessionID, id: SessionMessage.ID.make(`msg_${text}`), text, resume: false }),
        )
        if (res._tag !== "Success")
          return {
            op: action.op,
            slot: action.slot,
            promote: action.promote,
            ok: false,
            errorTag: shErrorTag(res.failure),
          }
        if (action.promote) yield* SessionInbox.promote(db, bus, sessionID, "steer").pipe(Effect.ignore)
        return { op: action.op, slot: action.slot, promote: action.promote, ok: true, errorTag: null }
      }
      const eff =
        action.op === "sh:archive"
          ? sessions.archive(sessionID)
          : action.op === "sh:unarchive"
            ? sessions.unarchive(sessionID)
            : sessions.remove(sessionID)
      const res = yield* Effect.result(eff)
      return {
        op: action.op,
        slot: action.slot,
        ok: res._tag === "Success",
        errorTag: res._tag === "Failure" ? shErrorTag(res.failure) : null,
      }
    }),
  )
}

export async function sessionHistoryObserve(app: CoreApp<SessionHistoryServices>): Promise<SessionHistorySnap> {
  const base = await locationLifecycleObserve(app)
  const shSessions: Record<string, ShSessionSnap> = {}
  for (const slot of SH_SLOTS) shSessions[shSessionId(slot)] = await observeShSession(app, shSessionId(slot))
  return { ...base, shSessions }
}

export function sessionHistoryChoices(
  state: SessionHistoryState,
  snap: SessionHistorySnap,
  step: number,
): Choice<SessionHistoryAction>[] {
  const out: Choice<SessionHistoryAction>[] = [...locationLifecycleChoices(state, snap, step)]
  for (const slot of SH_SLOTS) {
    const s = snap.shSessions[shSessionId(slot)]
    const present = s?.storePresent ?? false
    out.push(choice({ op: "sh:create", slot }, present ? 2 : 4))
    if (!present) continue
    out.push(choice({ op: "sh:update", slot }, 3))
    if (s.userTexts.length + s.inboxCount < 4) {
      out.push(
        choice({ op: "sh:prompt", slot, promote: true }, 3),
        choice({ op: "sh:prompt", slot, promote: false }, 2),
      )
    }
    out.push(choice({ op: s.archived ? "sh:unarchive" : "sh:archive", slot }, 2), choice({ op: "sh:remove", slot }, 2))
  }
  return out
}

export function sessionHistoryReply(state: SessionHistoryState, raw: unknown) {
  const r = raw as Record<string, unknown>
  const op = String(r.op)
  if (!SH_OPS.has(op)) {
    locationLifecycleReply(state, raw)
    return
  }
  const slot = r.slot as ShSlot
  if (op === "sh:create") {
    assert(r.id === shSessionId(slot) && r.dirSlot !== null, "sh.create-valid", JSON.stringify(r))
    if (r.adopted === true) assert(r.title !== r.reqTitle, "sh.create-adopt-preserves-title", JSON.stringify(r))
    state.shLive[slot] = true
    return
  }
  if (op === "sh:remove") {
    assert(r.ok === true || r.errorTag === "Session.NotFoundError", "sh.remove-ok-or-missing", JSON.stringify(r))
    delete state.shLive[slot]
    return
  }
  assert(r.ok === true || r.errorTag === "Session.NotFoundError", `sh.${op.slice(3)}-ok-or-missing`, JSON.stringify(r))
}

export function checkShSessionSnap(id: string, s: ShSessionSnap) {
  if (!s.storePresent) {
    assert(
      s.tableRowCount === 0 &&
        s.messageSeqs.length === 0 &&
        s.partRowCount === 0 &&
        s.inboxCount === 0 &&
        s.eventSeqs.length === 0,
      "sh.no-orphans",
      JSON.stringify({ id, s }),
    )
    return
  }
  assert(s.tableRowCount === 1 && s.storeTitle === s.tableTitle, "sh.store-table-match", JSON.stringify({ id, s }))
  assert(s.dirSlot !== null && s.eventSeqs.length >= 1, "sh.live-valid", JSON.stringify({ id, s }))
  for (let i = 1; i < s.messageSeqs.length; i += 1)
    assert(
      s.messageSeqs[i]! > s.messageSeqs[i - 1]!,
      "sh.msg-seq-monotonic",
      JSON.stringify({ id, seqs: s.messageSeqs }),
    )
  for (let i = 1; i < s.eventSeqs.length; i += 1)
    assert(s.eventSeqs[i]! > s.eventSeqs[i - 1]!, "sh.evt-seq-monotonic", JSON.stringify({ id, seqs: s.eventSeqs }))
}

export function sessionHistoryCheck(state: SessionHistoryState, snap: SessionHistorySnap) {
  locationLifecycleCheck(state, snap)
  for (const slot of SH_SLOTS) {
    const id = shSessionId(slot)
    const s = snap.shSessions[id]
    assert(s !== undefined, "sh.snap-has-slot", id)
    if (s) checkShSessionSnap(id, s)
  }
}

export const sessionHistoryHost = host<
  CoreApp<SessionHistoryServices>,
  SessionHistoryAction,
  unknown,
  SessionHistorySnap
>({
  open: (_ctx: HostCtx) => openCoreApp({ prefix: "session-history", buildLayer: buildSessionHistoryLayer }),
  close: (app) => app.close(),
  act: (app, action) => sessionHistoryAct(app, action),
  observe: (app) => sessionHistoryObserve(app),
})

export default test({
  ...locationLifecycleSimple,
  id: "session-history-simple",
  maxSteps: 16,
  hosts: { app: sessionHistoryHost },
  state: sessionHistoryState,
  choices: (w) => sessionHistoryChoices(w.state, w.snapshots.app, w.step),
  act: (w, a) => {
    w.hosts.app.send(a)
  },
  reply: (w, _sent, r) => sessionHistoryReply(w.state, r),
  check: (w) => sessionHistoryCheck(w.state, w.snapshots.app),
})
