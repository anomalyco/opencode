import { describe, expect, spyOn } from "bun:test"
import { Message, SystemPart } from "@opencode/ai/effect"
import { Agent } from "@opencode/core/agent"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Instructions } from "@opencode/core/instructions/index"
import { Location } from "@opencode/core/location"
import { Model } from "@opencode/core/model"
import { Plugin } from "@opencode/core/plugin"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { PluginHost } from "@opencode/core/plugin/host"
import { OptimizePlugin } from "@opencode/core/plugin/optimize"
import { Project } from "@opencode/core/project"
import { ProjectTable } from "@opencode/core/project/sql"
import { Provider } from "@opencode/core/provider"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionContext } from "@opencode/core/session/context"
import { SessionContextUsage } from "@opencode/core/session/context-usage"
import { routeSystemUpdate } from "@opencode/core/session/context-usage-classify"
import { COLD_RENDERERS } from "@opencode/core/session/context-usage-prompt"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionSchema } from "@opencode/core/session/schema"
import { InstructionStateTable, SessionMessageTable, SessionTable } from "@opencode/core/session/sql"
import { SessionSystemPrompt } from "@opencode/core/session/system-prompt"
import { Tool } from "@opencode/core/tool"
import type { SessionHooks } from "@opencode/plugin/effect/session"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { eq } from "drizzle-orm"
import { DateTime, Effect, Layer, Schema } from "effect"
import { testEffect } from "./lib/effect"
import { PluginTestLayer } from "./plugin/fixture"

const directory = AbsolutePath.make("/project")
const project = { id: Project.ID.global, directory, canonical: directory }
const itDb = testEffect(AppNodeBuilder.build(LayerNode.group([Database.node])))
const itPlugin = testEffect(PluginTestLayer)

const sid = (name: string) => SessionSchema.ID.make(`ses_${name}`)
const mid = (name: string) => SessionMessage.ID.make(`msg_${name}`)
const b64 = (text: string) => Buffer.from(text, "utf8").toString("base64")
const t0 = 1_700_000_000_000

const claudeRef = { providerID: "anthropic", id: "claude-sonnet-4" }
const gptRef = { providerID: "openai", id: "gpt-6.2" }

const seedSession = (
  db: Database.Interface["db"],
  id: SessionSchema.ID,
  opts?: {
    readonly agent?: string
    readonly model?: { readonly providerID: string; readonly id: string; readonly variant?: string }
  },
) =>
  Effect.gen(function* () {
    yield* db
      .insert(ProjectTable)
      .values({ id: Project.ID.global, worktree: directory, sandboxes: [] })
      .onConflictDoNothing()
      .run()
      .pipe(Effect.orDie)
    yield* db
      .insert(SessionTable)
      .values({
        id,
        project_id: Project.ID.global,
        slug: id,
        directory: "/project",
        title: id,
        version: "test",
        agent: Agent.ID.make(opts?.agent ?? "build"),
        model: opts?.model ?? claudeRef,
      })
      .run()
      .pipe(Effect.orDie)
  })

const insertMessage = (
  db: Database.Interface["db"],
  sessionID: SessionSchema.ID,
  seq: number,
  id: SessionMessage.ID,
  type: SessionMessage.Type,
  data: (typeof SessionMessageTable.$inferInsert)["data"],
) => db.insert(SessionMessageTable).values({ id, session_id: sessionID, seq, type, data }).run().pipe(Effect.orDie)

describe("SessionContextUsage", () => {
  itDb.effect(
    "attributes multi-turn deltas, media, inline data URIs, pre-filter ItemRef indices, model switch, effort role, cache ratios, and raw() offsets",
    () =>
      Effect.gen(function* () {
        const { db } = yield* Database.Service
        const sessionID = sid("usage_multiturn")
        yield* seedSession(db, sessionID, { model: claudeRef })

        const userPngB64 = b64("fake-png-bytes-user-0123456789")
        const toolPngB64 = b64("fake-png-bytes-from-tool-result-abcdef0123456789")
        const expectedUserBytes = Math.round(userPngB64.length * 0.75)
        const expectedToolBytes = Math.round(toolPngB64.length * 0.75)

        // 1. User message with filtered skill[0] (no text), kept skill[1], filtered file[0] (unsupported mime),
        //    kept text file[1], and first-turn image file[2].
        yield* insertMessage(db, sessionID, 1, mid("u1"), "user", {
          text: "Inspect the screenshot and project status.",
          skills: [
            { id: "sk_empty", name: "empty-skill" },
            { id: "sk_audit", name: "audit-skill", text: "Always verify token accounting carefully." },
          ],
          files: [
            { mime: "application/octet-stream", name: "ignored.bin", data: b64("bin"), source: { type: "inline" } },
            {
              mime: "text/plain",
              name: "src/notes.txt",
              data: b64("hello attached notes"),
              source: { type: "inline" },
            },
            { mime: "image/png", name: "screen.png", data: userPngB64, source: { type: "inline" } },
          ],
          time: { created: t0 },
        })

        // 2. Multi-source system-update notice (unsplit, routed to instructionSources[0]).
        const updateText = "<system-update>\nCatalog and skills changed.\n</system-update>"
        yield* insertMessage(db, sessionID, 2, mid("sys1"), "system", {
          text: updateText,
          metadata: { instructionSources: ["core/codemode", "core/skill-guidance"] },
          time: { created: t0 + 1 },
        })
        const routed = routeSystemUpdate(
          SessionMessage.System.make({
            id: mid("sys1"),
            type: "system",
            text: updateText,
            metadata: { instructionSources: ["core/codemode", "core/skill-guidance"] },
            time: { created: DateTime.makeUnsafe(t0 + 1) },
          }),
        )
        expect(routed).toHaveLength(1)
        expect(routed[0]?.source).toBe("core/codemode")
        expect(routed[0]?.chars).toBe(updateText.length)

        // 3. Turn 1 assistant on claude: content[0] empty text (skipped), content[1] reasoning, content[2] reply,
        //    plus codemode execute (mixed), pure files read, pure shell, and inline data: URI tool image.
        yield* insertMessage(db, sessionID, 3, mid("a1"), "assistant", {
          agent: "build",
          model: claudeRef,
          tokens: { input: 800, output: 150, reasoning: 600, cache: { read: 2_400, write: 800 } },
          content: [
            { type: "text", text: "" },
            { type: "reasoning", text: "Think through architecture\n".repeat(40) },
            { type: "text", text: "Running inspection tools now." },
            {
              type: "tool",
              id: "call_cm",
              name: "execute",
              state: {
                status: "completed",
                input: { code: "// mixed script\nreturn await tools.custom.run({})" },
                content: [
                  { type: "text", text: "mixed result ".repeat(30) },
                  { type: "file", mime: "image/png", name: "plot.png", uri: `data:image/png;base64,${toolPngB64}` },
                ],
                metadata: { toolCalls: [{ tool: "custom.run", input: {} }] },
              },
              time: { created: t0 + 2, completed: t0 + 3 },
            },
            {
              type: "tool",
              id: "call_read",
              name: "read",
              state: {
                status: "completed",
                input: { path: "src/index.ts" },
                content: [{ type: "text", text: "export const value = 42\n".repeat(25) }],
              },
              time: { created: t0 + 4, completed: t0 + 5 },
            },
            {
              type: "tool",
              id: "call_sh",
              name: "shell",
              state: {
                status: "completed",
                input: { command: "git status" },
                content: [{ type: "text", text: "On branch dev\nnothing to commit\n".repeat(15) }],
              },
              time: { created: t0 + 6, completed: t0 + 7 },
            },
          ],
          time: { created: t0 + 2, completed: t0 + 8 },
        })

        // 4. Synthetic notice between steps.
        yield* insertMessage(db, sessionID, 4, mid("syn1"), "synthetic", {
          text: "Watch notification: CI check finished.",
          description: "CI check finished",
          metadata: { source: "console.watch" },
          time: { created: t0 + 9 },
        })

        // 5. Turn 2 assistant on same model (measures provider delta across codemode/files/shell/reasoning/chat/notices).
        yield* insertMessage(db, sessionID, 5, mid("a2"), "assistant", {
          agent: "build",
          model: claudeRef,
          tokens: { input: 1_000, output: 100, reasoning: 400, cache: { read: 6_200, write: 800 } },
          content: [
            { type: "reasoning", text: "Second-step deep reasoning block ".repeat(40) },
            { type: "text", text: "All checks look healthy." },
          ],
          time: { created: t0 + 10, completed: t0 + 11 },
        })

        const preSwitch = yield* SessionContextUsage.get({ sessionID, topItems: 50 })
        const preSwitchReasoning = preSwitch.buckets.find((b) => b.id === "reasoning")?.tokens ?? 0
        const preSwitchReasoningItems = preSwitch.buckets.find((b) => b.id === "reasoning")?.items.length ?? 0
        expect(preSwitchReasoning).toBeGreaterThan(0)
        expect(preSwitchReasoningItems).toBeGreaterThan(0)

        // 6. Effort switch + cross-model switch to gpt-6.2 with smaller prompt (triggers reasoning pruning + rescaling).
        yield* insertMessage(db, sessionID, 6, mid("ms1"), "model-switched", {
          model: { ...gptRef, variant: "high" },
          previous: { ...gptRef, variant: "low" },
          time: { created: t0 + 12 },
        })

        yield* insertMessage(db, sessionID, 7, mid("u2"), "user", {
          text: "Summarize with GPT.",
          time: { created: t0 + 13 },
        })

        yield* insertMessage(db, sessionID, 8, mid("a3"), "assistant", {
          agent: "build",
          model: { ...gptRef, variant: "high" },
          tokens: { input: 1_200, output: 80, reasoning: 0, cache: { read: 4_200, write: 600 } },
          content: [{ type: "text", text: "Summary complete." }],
          time: { created: t0 + 14, completed: t0 + 15 },
        })

        const [usage, raw] = yield* Effect.all([
          SessionContextUsage.get({ sessionID, topItems: 50 }),
          SessionContextUsage.raw({ sessionID, includePrompt: true }),
        ])

        const byId = new Map(usage.buckets.map((b) => [b.id, b]))
        for (const id of ["codemode", "files", "shell", "chat", "notices", "media", "skills"] as const) {
          expect(byId.get(id)?.tokens ?? 0).toBeGreaterThan(0)
        }

        // First-turn user image + inline tool data: URI bytes.
        expect(usage.media.count).toBe(2)
        expect(usage.media.bytes).toBe(expectedUserBytes + expectedToolBytes)

        // Per-step deltas & model switch rescaling / reasoning pruning.
        expect(usage.steps).toHaveLength(3)
        expect(usage.steps[0]?.prompt).toBe(4000)
        expect(usage.steps[1]?.prompt).toBe(8000)
        expect(usage.steps[1]?.delta).toBe(4000)
        expect(usage.steps[2]?.prompt).toBe(6000)
        expect(usage.steps[2]?.delta).toBe(-2000)
        expect(usage.steps[2]?.modelSwitched).toBe(true)
        // Negative delta across model switch prunes carried reasoning and rescales buckets toward the new prompt total.
        expect(byId.get("reasoning")?.tokens ?? 0).toBeLessThan(preSwitchReasoning)
        expect(byId.get("reasoning")?.items.length ?? 0).toBeLessThan(preSwitchReasoningItems)
        const preSwitchFiles = preSwitch.buckets.find((b) => b.id === "files")?.tokens ?? 0
        expect(byId.get("files")?.tokens ?? 0).not.toBe(preSwitchFiles)
        const postSwitchSum = usage.buckets.reduce((sum, b) => sum + b.tokens, 0)
        const extra = usage.reconcile.kind === "under" ? usage.reconcile.unattributed : 0
        expect(Math.abs(postSwitchSum + extra - 6000)).toBeLessThanOrEqual(usage.buckets.length)

        // Pre-filter ItemRef.index preserved on skills, files, and assistant parts.
        const skillPart = raw.parts.find((p) => p.ref?.kind === "user_skill")
        expect(skillPart?.ref).toEqual({ kind: "user_skill", messageID: mid("u1"), index: 1, name: "audit-skill" })
        const textFilePart = raw.parts.find(
          (p) => p.ref?.kind === "message" && p.ref.messageID === mid("u1") && p.ref.name === "src/notes.txt",
        )
        expect(textFilePart?.ref?.index).toBe(1)
        const imgFilePart = raw.parts.find(
          (p) => p.ref?.kind === "message" && p.ref.messageID === mid("u1") && p.category === "media",
        )
        expect(imgFilePart?.ref?.index).toBe(2)
        const a1Reasoning = raw.parts.find((p) => p.ref?.kind === "reasoning" && p.ref.messageID === mid("a1"))
        expect(a1Reasoning?.ref?.index).toBe(1)
        const a1Text = raw.parts.find((p) => p.ref?.kind === "assistant_text" && p.ref.messageID === mid("a1"))
        expect(a1Text?.ref?.index).toBe(2)

        // Message.effort() wire role is "system" (both in AI schema helper and raw() projection).
        expect(Message.effort({ effort: "high", previous: "low" }).role).toBe("system")
        const effortPart = raw.parts.find((p) => p.ref?.kind === "message" && p.ref.messageID === mid("ms1"))
        expect(effortPart?.role).toBe("system")
        expect(effortPart?.title).toBe("Effort: high")

        // Cache hit ratios match cacheRead / (input + cacheRead + cacheWrite).
        const totIn = 800 + 1_000 + 1_200
        const totCr = 2_400 + 6_200 + 4_200
        const totCw = 800 + 800 + 600
        expect(usage.cache.lastPct).toBe(Math.round((4_200 / (1_200 + 4_200 + 600)) * 100))
        expect(usage.cache.sessionPct).toBe(Math.round((totCr / (totIn + totCr + totCw)) * 10_000) / 100)

        // raw() parts have monotonic index and cumulative offsetTokens.
        let offset = 0
        raw.parts.forEach((part, idx) => {
          expect(part.index).toBe(idx)
          expect(part.offsetTokens).toBe(offset)
          offset += part.tokens
        })
        expect(raw.totalEstimatedTokens).toBe(offset)
      }),
  )

  itDb.effect(
    "emits per-kept-message compaction items, summary, and <subagents> with compaction_kept / compaction_summary refs",
    () =>
      Effect.gen(function* () {
        const { db } = yield* Database.Service
        const sessionID = sid("usage_compacted")
        const childID = sid("child_worker")
        yield* seedSession(db, sessionID, { model: claudeRef })

        yield* insertMessage(db, sessionID, 1, mid("old"), "user", {
          text: "Old pre-checkpoint request that should not be kept.",
          time: { created: t0 },
        })
        yield* insertMessage(db, sessionID, 2, mid("ku"), "user", {
          text: "Kept user request inside recent window.",
          time: { created: t0 + 1 },
        })
        yield* insertMessage(db, sessionID, 3, mid("ka"), "assistant", {
          agent: "build",
          model: claudeRef,
          content: [{ type: "text", text: "Kept assistant response inside recent window." }],
          time: { created: t0 + 2, completed: t0 + 3 },
        })
        yield* insertMessage(db, sessionID, 4, mid("cmp1"), "compaction", {
          status: "completed",
          reason: "auto",
          summary: "Earlier work refactored context attribution and added raw inspection.",
          metadata: {
            keepID: mid("ku"),
            subagents: [{ id: childID, agent: "explore", title: "Scan repo", status: "running" }],
          },
          time: { created: t0 + 4 },
        })
        yield* insertMessage(db, sessionID, 5, mid("after_a"), "assistant", {
          agent: "build",
          model: claudeRef,
          tokens: { input: 500, output: 40, reasoning: 0, cache: { read: 0, write: 0 } },
          content: [{ type: "text", text: "Continuing after checkpoint." }],
          time: { created: t0 + 5, completed: t0 + 6 },
        })

        const [usage, raw] = yield* Effect.all([
          SessionContextUsage.get({ sessionID, topItems: 20 }),
          SessionContextUsage.raw({ sessionID }),
        ])

        expect(usage.compacted).toBe(true)
        expect(usage.compactionCount).toBe(1)

        const compactionParts = raw.parts.filter((p) => p.category === "compaction")
        expect(compactionParts.map((p) => p.title)).toEqual([
          "Checkpoint summary",
          "Kept user: Kept user request inside recent wi",
          "Kept reply: Kept assistant response inside re",
          "Checkpoint lists",
        ])
        expect(compactionParts[0]?.ref).toEqual({ kind: "compaction_summary", messageID: mid("cmp1") })
        expect(compactionParts[1]?.ref).toEqual({ kind: "compaction_kept", messageID: mid("ku"), index: 0 })
        expect(compactionParts[2]?.ref).toEqual({ kind: "compaction_kept", messageID: mid("ka"), index: 1 })
        expect(compactionParts[3]?.ref).toEqual({ kind: "compaction_summary", messageID: mid("cmp1") })
        expect(compactionParts[3]?.chars).toBeGreaterThan("<subagents>\n</subagents>".length)
        expect(raw.parts.some((p) => p.ref?.messageID === mid("old"))).toBe(false)

        const bucket = usage.buckets.find((b) => b.id === "compaction")
        expect(bucket?.tokens ?? 0).toBeGreaterThan(0)
        expect(bucket?.items.some((item) => item.ref?.kind === "compaction_summary")).toBe(true)
        expect(bucket?.items.some((item) => item.ref?.kind === "compaction_kept")).toBe(true)
      }),
  )

  itPlugin.effect(
    "matches OptimizePlugin hook output and keeps INSTRUCTION_SOURCE_ORDER aligned with COLD_RENDERERS",
    () =>
      Effect.gen(function* () {
        const agents = yield* Agent.Service
        const plugins = yield* Plugin.Service
        const hooks = yield* PluginHooks.Service
        yield* agents.transform((editor) => editor.update(Agent.ID.make("build"), () => {}))
        const pluginHost = yield* PluginHost.make(plugins, "test")
        yield* Effect.forEach(OptimizePlugin.Plugins, (plugin) => plugin.effect(pluginHost), { discard: true })

        const toolNames = ["execute", "shell", "read", "edit", "write"]
        const tools = Object.fromEntries(
          toolNames.map((name) => [name, { description: name, input: { type: "object" } }]),
        )
        const base = SessionSystemPrompt.make(toolNames)

        for (const modelID of ["gpt-6.2", "claude-sonnet-4", "trinity-large", "muse-1", "gemini-2.5-pro"]) {
          const event: SessionHooks["context"] = {
            sessionID: Session.ID.make("ses_optimize_parity"),
            agent: Agent.ID.make("build"),
            model: Model.Ref.make({ providerID: Provider.ID.make("test"), id: Model.ID.make(modelID) }),
            system: [SystemPart.make(base)],
            messages: [],
            tools,
            options: {},
          }
          yield* hooks.trigger("session", "context", event)
          expect(OptimizePlugin.apply(base, modelID, toolNames)).toBe(event.system[0]?.text)
        }

        expect(Object.keys(COLD_RENDERERS)).toEqual([...SessionContext.INSTRUCTION_SOURCE_ORDER])
      }),
  )

  itDb.effect(
    "caches live SessionContext.select() across get()/raw() and invalidates on model, agent, instThrough, instEpoch, or TTL",
    () =>
      Effect.gen(function* () {
        const { db } = yield* Database.Service
        const sessionID = sid("usage_select_cache")
        yield* seedSession(db, sessionID, { agent: "build", model: claudeRef })

        let selectCalls = 0
        const dateSource = Instructions.make({
          key: Instructions.Key.make("core/date"),
          codec: Schema.toCodecJson(Schema.String),
          read: Effect.succeed("Sun Dec 06 2026"),
          render: { initial: (v) => `Today's date: ${v}`, changed: (_p, v) => `Today's date: ${v}` },
        })

        const mockContext = Layer.mock(SessionContext.Service, {
          request: {} as SessionContext.Interface["request"],
          select: (id) =>
            Effect.sync(() => {
              selectCalls += 1
              return {
                session: { id } as SessionSchema.Info,
                agent: {
                  id: Agent.ID.make("build"),
                  info: { id: Agent.ID.make("build"), name: "build", permissions: [] } as unknown as Agent.Info,
                } as SessionContext.Selection["agent"],
                instructions: dateSource,
                tools: {
                  definitions: [{ name: "execute", description: "Run JS", input: { type: "object" } }],
                } as unknown as Tool.Snapshot,
              }
            }),
        })
        const mockLocation = Layer.succeed(Location.Service, Location.Service.of({ directory, project }))
        const env = Layer.mergeAll(mockContext, mockLocation)

        let fakeNow = 1_700_000_000_000
        const nowSpy = spyOn(Date, "now").mockImplementation(() => fakeNow)
        try {
          // First get() without includeText runs select() once and strips .text from result.
          const first = yield* SessionContextUsage.get({ sessionID }).pipe(Effect.provide(env))
          expect(selectCalls).toBe(1)
          expect(first.prompt.source).toBe("live")
          expect(first.prompt.system.every((s) => s.text === undefined)).toBe(true)
          expect(first.prompt.tools.every((t) => t.text === undefined)).toBe(true)

          // Repeated get() hits cache.
          yield* SessionContextUsage.get({ sessionID }).pipe(Effect.provide(env))
          expect(selectCalls).toBe(1)

          // raw({ includePrompt: true }) reuses the same full-text cached entry without re-running select().
          const raw = yield* SessionContextUsage.raw({ sessionID, includePrompt: true }).pipe(Effect.provide(env))
          expect(selectCalls).toBe(1)
          expect(raw.source).toBe("live")
          expect(raw.parts.some((p) => p.slot === "system" && typeof p.text === "string" && p.text.length > 0)).toBe(
            true,
          )
          expect(
            raw.parts.some((p) => p.slot === "tools" && typeof p.text === "string" && p.text.includes("execute")),
          ).toBe(true)

          // Model change invalidates cache.
          yield* db
            .update(SessionTable)
            .set({ model: gptRef })
            .where(eq(SessionTable.id, sessionID))
            .run()
            .pipe(Effect.orDie)
          yield* SessionContextUsage.get({ sessionID }).pipe(Effect.provide(env))
          expect(selectCalls).toBe(2)

          // Agent change invalidates cache.
          yield* db
            .update(SessionTable)
            .set({ agent: Agent.ID.make("plan") })
            .where(eq(SessionTable.id, sessionID))
            .run()
            .pipe(Effect.orDie)
          yield* SessionContextUsage.get({ sessionID }).pipe(Effect.provide(env))
          expect(selectCalls).toBe(3)

          // instThrough change invalidates cache.
          yield* db
            .insert(InstructionStateTable)
            .values({ session_id: sessionID, through_seq: 1, epoch_start: 0, initial_values: {}, current_values: {} })
            .run()
            .pipe(Effect.orDie)
          yield* SessionContextUsage.get({ sessionID }).pipe(Effect.provide(env))
          expect(selectCalls).toBe(4)

          // instEpoch change invalidates cache.
          yield* db
            .update(InstructionStateTable)
            .set({ epoch_start: 5 })
            .where(eq(InstructionStateTable.session_id, sessionID))
            .run()
            .pipe(Effect.orDie)
          yield* SessionContextUsage.get({ sessionID }).pipe(Effect.provide(env))
          expect(selectCalls).toBe(5)

          // TTL expiry (30_000 ms) invalidates cache.
          fakeNow += 30_001
          yield* SessionContextUsage.get({ sessionID }).pipe(Effect.provide(env))
          expect(selectCalls).toBe(6)
        } finally {
          nowSpy.mockRestore()
        }
      }),
  )
})
