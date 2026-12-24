import { describe, expect } from "bun:test"
import { and, asc, eq } from "drizzle-orm"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Bus } from "@opencode/core/bus"
import { Database } from "@opencode/core/database/database"
import { SessionProjector } from "@opencode/core/session/projector"
import { SessionSkillAdherenceService } from "@opencode/core/session/skill-adherence-service"
import { SessionSkillAdherence as A } from "@opencode/core/session/skill-adherence"
import { SessionEvent } from "@opencode/core/session/event"
import { SessionMessageTable, SessionTable } from "@opencode/core/session/sql"
import { ProjectTable } from "@opencode/core/project/sql"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { Project } from "@opencode/core/project"
import { SessionMessage } from "@opencode/core/session/message"
import { Skill } from "@opencode/core/skill"
import type { Agent } from "@opencode/schema/agent"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Effect, Layer } from "effect"
import { TestDatabase } from "./lib/database"
import { testEffect } from "./lib/effect"

// Why: deterministic integration of the durable synthetic
// path with an in-memory SQLite and an in-process Bus. No home OpenCode DB, no live service.
const knownSkills = ["todo", "coding-best-practice", "other"].map((id) =>
  Skill.Info.make({
    id: Skill.ID.make(id),
    name: Skill.Name.make(id),
    description: `Test skill ${id}`,
    path: AbsolutePath.make(`/skills/${id}/SKILL.md`),
    content: `body of ${id}`,
  }),
)
const layer = AppNodeBuilder.build(
  LayerNode.group([Database.node, Bus.node, SessionProjector.node, SessionSkillAdherenceService.node, Skill.node]),
  [
    TestDatabase.replacement,
    Bus.node.replace(Bus.configured({ persist: true })),
    // WHY: `validateInclude` compares against the skill registry; without a mock, custom mode rejects every ID.
    Skill.node.replace(Layer.mock(Skill.Service, { list: () => Effect.succeed(knownSkills) })),
  ],
)
const it = testEffect(layer)
const sessionID = Session.ID.make("ses_adherence")

const seed = Effect.gen(function* () {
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
})

const insertSkill = (id: string, seq: number) =>
  Effect.gen(function* () {
    const db = (yield* Database.Service).db
    yield* db
      .insert(SessionMessageTable)
      .values({
        id: SessionMessage.ID.create(),
        session_id: sessionID,
        type: "skill",
        seq,
        time_created: seq,
        time_updated: seq,
        // WHY: session_message.data is the encoded message payload, which includes `time.created`.
        data: { skill: Skill.ID.make(id), name: id, text: `body of ${id}`, time: { created: seq } },
      })
      .run()
      .pipe(Effect.orDie)
  })

/** WHY: read projected durable messages instead of a volatile bus stream; this is what the model sees. */
const published = Effect.gen(function* () {
  const db = (yield* Database.Service).db
  return yield* db
    .select({ seq: SessionMessageTable.seq, data: SessionMessageTable.data })
    .from(SessionMessageTable)
    .where(and(eq(SessionMessageTable.session_id, sessionID), eq(SessionMessageTable.type, "synthetic")))
    .orderBy(asc(SessionMessageTable.seq))
    .all()
    .pipe(Effect.orDie)
})

type Row = Effect.Success<typeof published>[number]
type SyntheticData = { readonly text?: string; readonly metadata?: Record<string, unknown> }
type AdherenceMeta = { readonly kind?: string; readonly skill?: string; readonly compactionSeq?: number }
// WHY: synthetic payloads are schemaless in the projected column; narrow once at this read boundary.
const data = (row: Row) => row.data as SyntheticData
const meta = (row: Row) => data(row).metadata?.skillAdherence as AdherenceMeta | undefined
const kind = (row: Row) => meta(row)?.kind
const text = (row: Row) => data(row).text ?? ""

// WHY: these fixtures exercise only id/mode/permissions, so the remaining Agent.Info fields are stubbed.
const primary = { id: "Build", mode: "primary", permissions: [] } as unknown as Agent.Info
const subagent = { id: "general", mode: "subagent", permissions: [] } as unknown as Agent.Info
const questionDenied = {
  id: "general",
  mode: "subagent",
  permissions: [{ action: "question", resource: "*", effect: "deny" }],
} as unknown as Agent.Info
// WHY (K06): denied primary keeps agentEnabled true, so the halt branch itself (not the
// subagent opt-out) decides fail-closed here.
const questionDeniedPrimary = {
  id: "Build",
  mode: "primary",
  permissions: [{ action: "question", resource: "*", effect: "deny" }],
} as unknown as Agent.Info
const session = { id: sessionID, permissions: undefined } as Session.Info
const settings: A.Settings = { mode: "big", followup: true, warn: { notice: 10, strong: 25, stop: 50 } }

const inject = (overrides: {
  readonly agent?: Agent.Info
  readonly compactionSeq?: number
  readonly settings?: typeof settings
  readonly ceiling?: number
  readonly baseTokens?: number
  readonly native?: boolean
}) =>
  Effect.gen(function* () {
    const service = yield* SessionSkillAdherenceService.Service
    yield* service.afterCompaction({
      sessionID,
      agent: overrides.agent ?? primary,
      session,
      compactionSeq: overrides.compactionSeq ?? 10,
      settings: overrides.settings ?? settings,
      ceiling: overrides.ceiling ?? 100_000,
      baseTokens: overrides.baseTokens ?? 1_000,
      native: overrides.native ?? false,
    })
    return yield* published
  })

describe("SessionSkillAdherenceService", () => {
  it.effect("S02/S03: big injects all loaded skills with wrapper and a compact notice", () =>
    Effect.gen(function* () {
      yield* seed
      yield* insertSkill("todo", 1)
      yield* insertSkill("coding-best-practice", 2)
      const rows = yield* inject({})
      const reinject = rows.filter((row) => kind(row) === "reinject")
      expect(reinject.length).toBe(2)
      expect(reinject.every((row) => text(row).includes("already active"))).toBe(true)
      expect(reinject.map((row) => meta(row)?.skill).sort()).toEqual(["coding-best-practice", "todo"])
      const notice = rows.find((row) => kind(row) === "notice")
      expect(text(notice!)).toContain("Context:")
      expect(text(notice!)).toContain("%")
    }),
  )

  it.effect("S04: custom injects only configured skills", () =>
    Effect.gen(function* () {
      yield* seed
      yield* insertSkill("todo", 3)
      yield* insertSkill("other", 4)
      const rows = yield* inject({ compactionSeq: 11, settings: { ...settings, mode: "custom", include: ["todo"] } })
      expect(rows.filter((row) => kind(row) === "reinject").map((row) => meta(row)?.skill)).toEqual(["todo"])
    }),
  )

  it.effect("S12: a replayed compaction event does not inject twice", () =>
    Effect.gen(function* () {
      yield* seed
      yield* insertSkill("todo", 5)
      yield* inject({ compactionSeq: 12 })
      yield* inject({ compactionSeq: 12 })
      const rows = yield* published
      expect(rows.filter((row) => kind(row) === "reinject").length).toBe(1)
    }),
  )

  it.effect("S08/S09: halt calls question when allowed, fails closed on deny", () =>
    Effect.gen(function* () {
      yield* seed
      yield* insertSkill("todo", 6)
      // WHY: a small base with a loaded skill pushes the skill share past `stop`, triggering the halt.
      const rows = yield* inject({ compactionSeq: 13, baseTokens: 10 })
      expect(rows.filter((row) => kind(row) === "reinject").length).toBe(0)
      const halted = rows.find((row) => kind(row) === "notice")
      expect(text(halted!)).toContain("Call the question tool")
      yield* inject({
        compactionSeq: 14,
        agent: questionDenied,
        baseTokens: 10,
        settings: { ...settings, agents: { general: true } },
      })
      const all = yield* published
      expect(all.filter((row) => kind(row) === "notice").length).toBe(2)
      expect(text(all.at(-1)!)).toContain("not permitted")
      // WHY (K06): on deny there must be no call instruction anywhere in the shared text.
      expect(text(all.at(-1)!)).not.toContain("Call the question tool")
      expect(text(all.at(-1)!)).not.toContain("multiple: true")
      expect(text(all.at(-1)!)).not.toContain("Select skills to keep")
    }),
  )

  it.effect("K06: both halt reasons instruct the question call only when permitted", () =>
    Effect.gen(function* () {
      yield* seed
      yield* insertSkill("todo", 30)
      // WHY: `stop` = share >= warn.stop at a tiny base; `ceiling` = total >= E at a tiny share.
      yield* inject({ compactionSeq: 30, baseTokens: 10 })
      yield* inject({ compactionSeq: 31, agent: questionDeniedPrimary, baseTokens: 10 })
      // WHY: the wrapped fixture skill estimates 32 tokens, so 99_990 + 32 crosses E=100_000.
      yield* inject({ compactionSeq: 32, baseTokens: 99_990, ceiling: 100_000 })
      yield* inject({ compactionSeq: 33, agent: questionDeniedPrimary, baseTokens: 99_990, ceiling: 100_000 })
      const rows = yield* published
      const noticeAt = (seq: number) => text(rows.find((row) => kind(row) === "notice" && meta(row)?.compactionSeq === seq)!)
      const math = /Context: \d+ tokens; skills: \d+ tokens \(\d+%\); E: 100000 tokens\./
      for (const seq of [30, 32]) {
        const halted = noticeAt(seq)
        expect(halted).toContain("Skills: todo")
        expect(halted).toMatch(math)
        expect(halted).toContain("E: 100000 tokens")
        expect(halted).toContain("Call the question tool with multiple: true")
      }
      expect(noticeAt(30)).toContain("hard share limit")
      expect(noticeAt(32)).toContain("compaction ceiling E")
      for (const seq of [31, 33]) {
        const denied = noticeAt(seq)
        expect(denied).toContain("not permitted")
        expect(denied).not.toContain("Call the question tool")
        expect(denied).not.toContain("multiple: true")
        expect(denied).not.toContain("Select skills to keep")
      }
      expect(noticeAt(31)).toContain("hard share limit")
      expect(noticeAt(33)).toContain("compaction ceiling E")
      expect(rows.filter((row) => kind(row) === "reinject").length).toBe(0)
    }),
  )

  it.effect("S10/S11: opt-out excludes a skill until it is re-enabled", () =>
    Effect.gen(function* () {
      yield* seed
      yield* insertSkill("todo", 7)
      yield* insertSkill("other", 8)
      const bus = yield* Bus.Service
      const control = (action: "exclude" | "include") =>
        bus.publish(SessionEvent.Synthetic, {
          sessionID,
          text: "",
          metadata: { skillAdherence: { kind: action, skill: "todo" } },
        })
      yield* control("exclude")
      const excluded = yield* inject({ compactionSeq: 15 })
      expect(excluded.filter((row) => kind(row) === "reinject").map((row) => meta(row)?.skill)).toEqual(["other"])
      yield* control("include")
      const restored = yield* inject({ compactionSeq: 16 })
      expect(
        restored
          .filter((row) => kind(row) === "reinject" && meta(row)?.compactionSeq === 16)
          .map((row) => meta(row)?.skill)
          .sort(),
      ).toEqual([
        "other",
        "todo",
      ])
    }),
  )

  it.effect("S13/S16: subagents and native compaction do not inject", () =>
    Effect.gen(function* () {
      yield* seed
      yield* insertSkill("todo", 9)
      yield* inject({ agent: subagent, compactionSeq: 17 })
      yield* inject({ compactionSeq: 18, native: true })
      const rows = yield* published
      expect(rows.filter((row) => kind(row) === "reinject").length).toBe(0)
    }),
  )

  it.effect("K03: native compaction publishes one factual provider-managed hint, replay-safe", () =>
    Effect.gen(function* () {
      yield* seed
      yield* insertSkill("todo", 20)
      yield* inject({ compactionSeq: 19, native: true })
      yield* inject({ compactionSeq: 19, native: true })
      const rows = yield* published
      const notices = rows.filter((row) => kind(row) === "notice" && meta(row)?.compactionSeq === 19)
      expect(notices.length).toBe(1)
      expect(text(notices[0]!)).toContain("provider-managed")
      expect(text(notices[0]!)).not.toContain("STOP")
      expect(text(notices[0]!)).not.toContain("question")
      expect(rows.filter((row) => kind(row) === "reinject").length).toBe(0)

      const before = (yield* published).length
      yield* inject({ compactionSeq: 21, native: true, settings: { ...settings, mode: "off" } })
      yield* inject({ compactionSeq: 22, native: true, agent: subagent })
      expect((yield* published).length).toBe(before)
    }),
  )
})
