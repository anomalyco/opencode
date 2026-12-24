import { TestAI } from "@opencode/ai/testing"
import { expect, test } from "bun:test"
import { StreamEvent, type LLMRequest } from "@opencode/ai/effect"
import { ChatCompletions } from "@opencode/ai/apis"
import { and, asc, eq } from "drizzle-orm"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { aiClient } from "@opencode/core/effect/app-node-platform"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Bus } from "@opencode/core/bus"
import { Database } from "@opencode/core/database/database"
import { Job } from "@opencode/core/job"
import { SessionProjector } from "@opencode/core/session/projector"
import { SessionCompaction } from "@opencode/core/session/compaction"
import { SessionModelRequest } from "@opencode/core/session/model-request"
import { SessionStore } from "@opencode/core/session/store"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { SessionSkillAdherence as A } from "@opencode/core/session/skill-adherence"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { Skill } from "@opencode/core/skill"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionMessageTable, SessionTable } from "@opencode/core/session/sql"
import { ProjectTable } from "@opencode/core/project/sql"
import { Session } from "@opencode/core/session"
import { Project } from "@opencode/core/project"
import { Location } from "@opencode/core/location"
import { Agent } from "@opencode/core/agent"
import { AbsolutePath } from "@opencode/core/schema"
import { Skill as SkillSchema } from "@opencode/schema/skill"
import { Token } from "@opencode/core/util/token"
import { DateTime, Effect, Layer, Stream } from "effect"
import { testEffect } from "./lib/effect"
import { languageModel } from "../../ai/test/lib/model"
import { TestDatabase } from "./lib/database"

// WHY (K01): this is the productive compaction path (real SessionCompaction.Service -> durable
// Compaction.Ended -> SessionSkillAdherenceService), never a direct E injection into measure/afterCompaction.
const summary = "## Objective\n- deterministic summary"
const summaryTokens = Token.estimate(summary)
const model = languageModel({
  id: "summary-model",
  provider: "test",
  api: ChatCompletions.with({ baseURL: "https://api.openai.com/v1", metadataKey: "openai" }),
})
const client = TestAI.layer({
  stream: (_request: LLMRequest) =>
    Stream.make(
      StreamEvent.textDelta({ id: "summary", text: summary }),
      StreamEvent.finish({
        reason: "stop",
        usage: {
          inputTokens: 15,
          outputTokens: 6,
          nonCachedInputTokens: 10,
          cacheReadInputTokens: 3,
          cacheWriteInputTokens: 2,
          reasoningTokens: 2,
        },
      }),
    ),
  generate: () => Effect.die("unused"),
})
const knownSkills = ["todo"].map((id) =>
  SkillSchema.Info.make({
    id: SkillSchema.ID.make(id),
    name: SkillSchema.Name.make(id),
    description: `Test skill ${id}`,
    path: AbsolutePath.make(`/skills/${id}/SKILL.md`),
    content: `body of ${id}`,
  }),
)
const layer = AppNodeBuilder.build(
  LayerNode.group([
    Database.node,
    Bus.node,
    Job.node,
    SessionProjector.node,
    SessionStore.node,
    SessionCompaction.node,
    SessionModelRequest.node,
    PluginHooks.node,
  ]),
  [
    TestDatabase.replacement,
    Bus.node.replace(Bus.configured({ persist: true })),
    aiClient.replace(client),
    Location.node.replace(Location.boundNode({ directory: AbsolutePath.make("/project") })),
    Skill.node.replace(Layer.mock(Skill.Service, { list: () => Effect.succeed(knownSkills) })),
  ],
)
const it = testEffect(layer)

const text = (tokens: number) => "x".repeat(tokens * 4)
const skillText = (tokens: number) => "x".repeat(Math.max(0, tokens * 4 - (A.WRAPPER.length + 2)))

const insert = (sessionID: Session.ID, skillBody: string) =>
  Effect.gen(function* () {
    const db = (yield* Database.Service).db
    yield* db
      .insert(ProjectTable)
      .values({ id: Project.ID.global, worktree: AbsolutePath.make("/project"), sandboxes: [] })
      .onConflictDoNothing()
      .run()
      .pipe(Effect.orDie)
    yield* db
      .insert(SessionTable)
      .values({
        id: sessionID,
        project_id: Project.ID.global,
        slug: sessionID,
        directory: "/project",
        title: sessionID,
        version: "test",
      })
      .run()
      .pipe(Effect.orDie)
    yield* db
      .insert(SessionMessageTable)
      .values({
        id: SessionMessage.ID.create(),
        session_id: sessionID,
        type: "skill",
        seq: 1,
        time_created: 0,
        time_updated: 0,
        data: { skill: "todo", name: "todo", text: skillBody, time: { created: 0 } },
      })
      .run()
      .pipe(Effect.orDie)
    return yield* (yield* SessionStore.Service).get(sessionID).pipe(Effect.flatMap((s) => (s ? Effect.succeed(s) : Effect.die("missing"))))
  })

const synthetics = (sessionID: Session.ID) =>
  Effect.gen(function* () {
    const db = (yield* Database.Service).db
    return yield* db
      .select({ data: SessionMessageTable.data })
      .from(SessionMessageTable)
      .where(and(eq(SessionMessageTable.session_id, sessionID), eq(SessionMessageTable.type, "synthetic")))
      .orderBy(asc(SessionMessageTable.seq))
      .all()
      .pipe(Effect.orDie)
  })

type Case = {
  readonly name: string
  readonly B: number
  readonly E: number
  readonly baseTokens: number
  readonly skillTokens: number
  readonly thresholds?: readonly { readonly context: number; readonly percent: string }[]
  readonly compactionThreshold?: number
  readonly compactionThresholdPercent?: string
  readonly reinject: boolean
}

const cases: readonly Case[] = [
  { name: "K01-1 between E and B", B: 850000, E: 300000, baseTokens: 290000, skillTokens: 20000, reinject: false },
  { name: "K01-2 equality stops", B: 850000, E: 300000, baseTokens: 280000, skillTokens: 20000, reinject: false },
  { name: "K01-3 below E and 50%", B: 850000, E: 300000, baseTokens: 279999, skillTokens: 20000, reinject: true },
  {
    name: "K01-4 classes disabled",
    B: 850000,
    E: 850000,
    baseTokens: 290000,
    skillTokens: 20000,
    thresholds: [],
    reinject: true,
  },
  { name: "K01-5 exact 50% share stops", B: 850000, E: 300000, baseTokens: 10000, skillTokens: 10000, reinject: false },
  {
    name: "K01-6 model percent 40%",
    B: 850000,
    E: 400000,
    baseTokens: 390000,
    skillTokens: 20000,
    compactionThresholdPercent: "40%",
    reinject: false,
  },
  {
    name: "K01-7 absolute override 200000",
    B: 850000,
    E: 200000,
    baseTokens: 190000,
    skillTokens: 20000,
    compactionThreshold: 200000,
    compactionThresholdPercent: "40%",
    reinject: false,
  },
]

for (const c of cases) {
  it.effect(c.name, () =>
    Effect.gen(function* () {
      const body = skillText(c.skillTokens)
      const skill = { id: "todo", name: "todo", text: body }
      // WHY (K01): exact baseTokens comes from the real post-compaction estimator with keep=0 and no tools/instructions.
      expect(Token.estimate(A.wrap(skill))).toBe(c.skillTokens)
      const systemTokens = c.baseTokens - summaryTokens
      expect(systemTokens).toBeGreaterThan(0)
      const sessionID = Session.ID.make(`ses_${c.name.replace(/[^a-z0-9]/gi, "_")}`)
      const session = yield* insert(sessionID, body)
      const compaction = yield* SessionCompaction.Service
      yield* compaction.transform((editor) =>
        editor.configure({
          keep: 0,
          ...(c.thresholds === undefined ? {} : { thresholds: c.thresholds }),
          skillAdherence: { mode: "big", followup: true, warn: { notice: 10, strong: 25, stop: 50 } },
        }),
      )
      const context = {
        session,
        messages: [
          SessionMessage.User.make({
            id: SessionMessage.ID.create(),
            type: "user",
            text: "compact me",
            time: { created: DateTime.makeUnsafe(0) },
          }),
        ],
        model: {
          ...SessionRunnerModel.resolved(model, {
            capabilities: { tools: true, input: ["text", "image"], output: ["text"] },
            cost: [],
            limit: { context: 0, input: 1000000, output: 32000 },
          }),
          ...(c.compactionThreshold === undefined ? {} : { compactionThreshold: c.compactionThreshold }),
          ...(c.compactionThresholdPercent === undefined
            ? {}
            : { compactionThresholdPercent: c.compactionThresholdPercent }),
        },
        agent: {
          id: Agent.defaultID,
          info: { ...Agent.Info.default(Agent.defaultID), system: text(systemTokens) },
        },
        initial: [],
        tools: { definitions: [], execute: () => Effect.die("unused") },
      }
      const B = SessionCompaction.calculateCeiling(context.model.limit, undefined)
      const E = SessionCompaction.triggerCeiling(context.model.limit, undefined, context.model.compactionThreshold, {
        percent: context.model.compactionThresholdPercent,
        thresholds: c.thresholds ?? SessionCompaction.DEFAULT_THRESHOLDS,
      })
      expect(B).toBe(c.B)
      expect(E).toBe(c.E)

      const outcome = yield* compaction.compact({
        reason: "auto",
        context,
        // WHY (K01): estimate only decides that compaction is due; it is never passed as E to adherence.
        estimate: { measured: Math.max(c.E + 1000, 400000), estimated: 0 },
      })
      expect(outcome.status).toBe("completed")
      const rows = (yield* synthetics(sessionID)).map((row) => row.data as { text?: string; metadata?: Record<string, unknown> })
      const notice = rows.find((row) => (row.metadata?.skillAdherence as any)?.kind === "notice")?.text ?? ""
      const reinjected = rows.filter((row) => (row.metadata?.skillAdherence as any)?.kind === "reinject")
      expect(notice).toContain(`E: ${c.E} tokens`)
      expect(reinjected).toHaveLength(c.reinject ? 1 : 0)
      console.log(
        `K01 ${c.name} B=${B} E=${E} base=${c.baseTokens} skills=${c.skillTokens} total=${c.baseTokens + c.skillTokens} reinject=${reinjected.length > 0} notice=${notice.replace(/\n/g, " | ")}`,
      )
    }),
  )
}

// WHY (K03): a hook-supplied native window is a real native completion on the productive
// path (deliver -> fromHook -> Compaction.Ended). The service must publish exactly one
// provider-managed hint and never re-inject; a failed native compaction publishes none.
const nativeContext = (session: Session.Info) => ({
  session,
  messages: [
    SessionMessage.User.make({
      id: SessionMessage.ID.create(),
      type: "user",
      text: "compact me natively",
      time: { created: DateTime.makeUnsafe(0) },
    }),
  ],
  model: {
    ...SessionRunnerModel.resolved(model, {
      capabilities: { tools: true, input: ["text", "image"], output: ["text"] },
      cost: [],
      limit: { context: 0, input: 1000000, output: 32000 },
      compaction: { type: "native" as const },
    }),
  },
  agent: { id: Agent.defaultID, info: Agent.Info.default(Agent.defaultID) },
  initial: [] as never[],
  tools: { definitions: [], execute: () => Effect.die("unused") },
})

it.effect("K03 productive native completion publishes one provider-managed hint", () =>
  Effect.gen(function* () {
    const sessionID = Session.ID.make("ses_k03_native")
    const session = yield* insert(sessionID, "body of todo")
    const hooks = yield* PluginHooks.Service
    yield* hooks.register("session", "compaction", (event) =>
      Effect.sync(() => {
        event.result = {
          summary: "",
          native: { messages: [{ role: "user", content: [{ type: "text", text: "provider window" }] }] },
        }
      }),
    )
    const compaction = yield* SessionCompaction.Service
    yield* compaction.transform((editor) =>
      editor.configure({ keep: 0, skillAdherence: { mode: "big", followup: true, warn: { notice: 10, strong: 25, stop: 50 } } }),
    )
    const outcome = yield* compaction.compact({
      reason: "manual",
      context: nativeContext(session),
      inputID: SessionMessage.ID.create(),
    })
    expect(outcome.status).toBe("completed")
    const rows = (yield* synthetics(sessionID)).map((row) => row.data as { text?: string; metadata?: Record<string, unknown> })
    expect(rows.filter((row) => (row.metadata?.skillAdherence as any)?.kind === "reinject")).toHaveLength(0)
    const notices = rows.filter((row) => (row.metadata?.skillAdherence as any)?.kind === "notice")
    expect(notices).toHaveLength(1)
    expect(notices[0]?.text).toContain("provider-managed")
    expect(notices[0]?.text).not.toContain("STOP")
    console.log(`K03 productive native notice=${(notices[0]?.text ?? "").replace(/\n/g, " | ")}`)
  }),
)

it.effect("K03 failed native compaction publishes no adherence hint", () =>
  Effect.gen(function* () {
    const sessionID = Session.ID.make("ses_k03_native_failed")
    const session = yield* insert(sessionID, "body of todo")
    const compaction = yield* SessionCompaction.Service
    yield* compaction.transform((editor) =>
      editor.configure({ keep: 0, skillAdherence: { mode: "big", followup: true, warn: { notice: 10, strong: 25, stop: 50 } } }),
    )
    const outcome = yield* compaction.compact({
      reason: "manual",
      context: nativeContext(session),
      inputID: SessionMessage.ID.create(),
    })
    expect(outcome.status).toBe("failed")
    expect(yield* synthetics(sessionID)).toHaveLength(0)
    console.log(`K03 failed native outcome=${JSON.stringify(outcome)}`)
  }),
)
