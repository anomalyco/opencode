import { describe, expect, spyOn } from "bun:test"
import { SessionContextUsage as SessionContextUsageSchema } from "@opencode/schema/session-context-usage"
import { Agent } from "@opencode/core/agent"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Instructions } from "@opencode/core/instructions/index"
import { Location } from "@opencode/core/location"
import { Project } from "@opencode/core/project"
import { ProjectTable } from "@opencode/core/project/sql"
import { AbsolutePath } from "@opencode/core/schema"
import { BlobStore } from "@opencode/core/blob-store"
import { SessionBlob } from "@opencode/core/session/blob"
import { BlobV2Table } from "@opencode/core/blob-store/sql"
import { SessionCompaction } from "@opencode/core/session/compaction"
import { SessionContext } from "@opencode/core/session/context"
import { SessionContextUsage } from "@opencode/core/session/context-usage"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { routeSystemUpdate } from "@opencode/core/session/context-usage-classify"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionSchema } from "@opencode/core/session/schema"
import {
  BlobRefTable,
  InstructionBlobTable,
  InstructionStateTable,
  SessionMessageTable,
  SessionTable,
} from "@opencode/core/session/sql"
import { SessionStored } from "@opencode/core/session/stored"
import type { Tool } from "@opencode/core/tool"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { DateTime, Effect, Layer, Schema } from "effect"
import { testEffect } from "./lib/effect"

const directory = AbsolutePath.make("/project")
const project = { id: Project.ID.global, directory, canonical: directory }
const itDb = testEffect(AppNodeBuilder.build(LayerNode.group([Database.node])))
const sid = (name: string) => SessionSchema.ID.make(`ses_${name}`)
const mid = (name: string) => SessionMessage.ID.make(`msg_${name}`)
const b64 = (text: string) => Buffer.from(text, "utf8").toString("base64")
const t0 = 1_700_000_000_000
const claudeRef = { providerID: "anthropic", id: "claude-sonnet-4" }
const mockGlobal = Layer.succeed(Global.Service, {
  home: "/home/dev",
  config: "/home/dev/.config/opencode",
} as Global.Interface)

const seedSession = (db: Database.Interface["db"], id: SessionSchema.ID) =>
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
        agent: Agent.ID.make("build"),
        model: claudeRef,
      })
      .run()
      .pipe(Effect.orDie)
  })

const insertMsg = (
  db: Database.Interface["db"],
  sessionID: SessionSchema.ID,
  seq: number,
  id: SessionMessage.ID,
  type: SessionMessage.Type,
  data: (typeof SessionMessageTable.$inferInsert)["data"],
) => db.insert(SessionMessageTable).values({ id, session_id: sessionID, seq, type, data }).run().pipe(Effect.orDie)

const seedBlob = (
  db: Database.Interface["db"],
  sessionID: SessionSchema.ID,
  messageID: SessionMessage.ID,
  seq: number,
  mime: string,
  bytes: number,
  dims?: { readonly width: number; readonly height: number },
) =>
  Effect.gen(function* () {
    const raw = Buffer.from(`blob-${mime}-${bytes}-${seq}`)
    const { hash } = BlobStore.Bytes.of(raw)
    const blobID = BlobStore.ID.create()
    yield* db
      .insert(BlobV2Table)
      .values({
        id: blobID,
        session_id: sessionID,
        hash,
        mime,
        bytes,
        width: dims?.width ?? null,
        height: dims?.height ?? null,
        time_created: 0,
        time_updated: 0,
      })
      .onConflictDoNothing()
      .run()
      .pipe(Effect.orDie)
    yield* db
      .insert(BlobRefTable)
      .values({ session_id: sessionID, message_id: messageID, blob_id: blobID, seq })
      .onConflictDoNothing()
      .run()
      .pipe(Effect.orDie)
    return SessionStored.ref(hash)
  })

describe("SessionContextUsage", () => {
  itDb.effect(
    "computes unscaled buckets, tool call+result merges, cache misses, topItems, and 1:1 ItemRef alignment",
    () =>
      Effect.gen(function* () {
        const { db } = yield* Database.Service
        const sessionID = sid("slim_core")
        yield* seedSession(db, sessionID)

        // Cold persisted instruction baseline with global + local AGENTS.md files + codemode catalog
        const instFiles = [
          { path: "/home/dev/.config/opencode/AGENTS.md", content: "Global rules: be concise." },
          { path: "/project/AGENTS.md", content: "Local rules: keep PRs small." },
        ]
        const hInst = Instructions.hash(instFiles)
        const hCm = Instructions.hash({ catalog: "execute(code)" })
        yield* db
          .insert(InstructionBlobTable)
          .values([
            { hash: hInst, value: instFiles },
            { hash: hCm, value: { catalog: "execute(code)" } },
          ])
          .run()
          .pipe(Effect.orDie)
        yield* db
          .insert(InstructionStateTable)
          .values({
            session_id: sessionID,
            epoch_start: 1,
            through_seq: 1,
            initial_values: { "core/instructions": hInst, "core/codemode": hCm },
            current_values: { "core/instructions": hInst, "core/codemode": hCm },
          })
          .run()
          .pipe(Effect.orDie)

        yield* insertMsg(db, sessionID, 1, mid("u1"), "user", {
          text: "Run a quick inspection.",
          skills: [
            { id: "sk_empty", name: "empty" },
            { id: "sk_audit", name: "audit", text: "Always verify token math." },
          ],
          time: { created: t0 },
        })
        yield* insertMsg(db, sessionID, 2, mid("sys1"), "system", {
          text: "<system-update>Catalog refreshed.</system-update>",
          metadata: { instructionSources: ["core/codemode", "core/skill-guidance"] },
          time: { created: t0 + 1 },
        })
        // Step 1: initial request, produces encrypted reasoning + codemode execute call (mixed tools -> codemode) + 2 file reads
        yield* insertMsg(db, sessionID, 3, mid("a1"), "assistant", {
          agent: Agent.ID.make("build"),
          model: claudeRef,
          finish: "tool-calls",
          tokens: { input: 200, output: 120, reasoning: 300, cache: { read: 800, write: 100 } },
          content: [
            { type: "reasoning", text: "", native: { signature: "enc_sig" } },
            {
              type: "tool",
              id: "call_cm1",
              name: "execute",
              state: {
                status: "completed",
                input: { code: "return await tools.custom.ping()" },
                content: [{ type: "text", text: "pong ".repeat(40) }],
                metadata: { toolCalls: [{ tool: "custom.ping", input: {} }] },
              },
              time: { created: t0 + 2, ran: t0 + 3, completed: t0 + 4 },
            },
            {
              type: "tool",
              id: "call_r1",
              name: "read",
              state: {
                status: "completed",
                input: { path: "a.ts" },
                content: [{ type: "text", text: "alpha ".repeat(30) }],
              },
              time: { created: t0 + 2, ran: t0 + 3, completed: t0 + 4 },
            },
            {
              type: "tool",
              id: "call_r2",
              name: "read",
              state: {
                status: "completed",
                input: { path: "b.ts" },
                content: [{ type: "text", text: "beta ".repeat(50) }],
              },
              time: { created: t0 + 2, ran: t0 + 3, completed: t0 + 4 },
            },
          ],
          time: { created: t0 + 2, completed: t0 + 5 },
        })
        // Step 2: cache miss (cacheRead / prompt = 200 / 2000 = 0.1 < 0.5), final reply (after step 2 -> excluded from buckets, present in raw)
        yield* insertMsg(db, sessionID, 4, mid("a2"), "assistant", {
          agent: Agent.ID.make("build"),
          model: claudeRef,
          finish: "stop",
          tokens: { input: 1600, output: 90, reasoning: 0, cache: { read: 200, write: 200 } },
          content: [{ type: "text", text: "All done!" }],
          time: { created: t0 + 6, completed: t0 + 7 },
        })

        const [usage, raw] = yield* Effect.all([
          SessionContextUsage.get({ sessionID, topItems: 1 }),
          SessionContextUsage.raw({ sessionID, includePrompt: true }),
        ]).pipe(Effect.provide(mockGlobal))

        Schema.decodeUnknownSync(SessionContextUsageSchema.Info)(usage)
        Schema.decodeUnknownSync(SessionContextUsageSchema.RawInfo)(raw)
        expect(usage.prompt.source).toBe("estimated")
        expect(usage.throughSeq).toBe(4)
        expect(usage.compacted).toBe(false)
        expect(usage.window.measured).toBe(2000)
        expect(usage.window.limit).toBe(0)
        expect(usage.window.lastOutput).toBe(90)
        // Unscaled: estimatedTotal equals exact sum of bucket tokens even though measured is 2000.
        expect(usage.estimatedTotal).toBe(usage.buckets.reduce((s, b) => s + b.tokens, 0))
        expect(usage.cache.misses).toBe(1)
        expect(usage.cache.last).toEqual({ input: 1600, cacheRead: 200, cacheWrite: 200 })
        expect(usage.cache.session).toEqual({ input: 1800, cacheRead: 1000, cacheWrite: 300 })
        expect(usage.steps).toHaveLength(2)
        expect(usage.steps[0]!.seq).toBe(3)
        expect(usage.steps[1]!.delta).toBe(900)

        // Global vs local AGENTS.md split in cold mode
        expect(usage.buckets.find((b) => b.id === "agents_global")?.tokens).toBeGreaterThan(0)
        expect(usage.buckets.find((b) => b.id === "agents_local")?.tokens).toBeGreaterThan(0)

        // Encrypted reasoning seeded from a1.tokens.reasoning (exact in raw; step-2 delta-calibrated in usage)
        expect(raw.parts.find((p) => p.category === "reasoning")?.tokens).toBe(300)
        expect(usage.buckets.find((b) => b.id === "reasoning")?.tokens).toBeGreaterThan(300)

        // topItems=1 caps files bucket items to 1 (while count stays 2)
        const files = usage.buckets.find((b) => b.id === "files")!
        expect(files.count).toBe(2)
        expect(files.items).toHaveLength(1)
        expect(files.items[0]!.label).toBe("b.ts")

        // Codemode tool pair merged by callID with inTok + outTok tracked
        const cm = usage.buckets.find((b) => b.id === "codemode")!
        expect(cm.count).toBe(1)
        expect(cm.inTok).toBeGreaterThan(0)
        expect(cm.outTok).toBeGreaterThan(0)
        expect((cm.inTok ?? 0) + (cm.outTok ?? 0)).toBe(cm.tokens)
        const cmRef = cm.items[0]!.ref!
        expect(cmRef).toEqual({ kind: "part", messageID: mid("a1"), partID: "call_cm1", toolName: "execute" })
        expect(raw.parts.filter((p) => p.ref?.kind === "part" && p.ref.partID === "call_cm1")).toHaveLength(2)

        // Final reply after lastStep appears in raw() but keeps sequential offsetTokens
        expect(raw.parts.some((p) => p.ref?.kind === "part" && p.ref.messageID === mid("a2"))).toBe(true)
        let off = 0
        for (const p of raw.parts) {
          expect(p.offsetTokens).toBe(off)
          off += p.tokens
        }

        // Every BucketItem ref matches a RawPart ref 1:1
        for (const b of usage.buckets) {
          for (const it of b.items) {
            if (!it.ref) continue
            expect(raw.parts.some((p) => JSON.stringify(p.ref) === JSON.stringify(it.ref))).toBe(true)
          }
        }

        // routeSystemUpdate uses metadata.instructionSources[0]
        const spans = routeSystemUpdate(
          SessionMessage.System.make({
            id: mid("sys1"),
            type: "system",
            text: "<system-update>x</system-update>",
            metadata: { instructionSources: ["core/mcp-guidance"] },
            time: { created: DateTime.makeUnsafe(t0) },
          }),
        )
        expect(spans[0]?.cat).toBe("mcp")
      }),
  )

  itDb.effect("sizes zero-blob FileRef image/pdf/audio/video attachments and tool refs via estimateMedia", () =>
    Effect.gen(function* () {
      const { db } = yield* Database.Service
      const sessionID = sid("slim_media")
      yield* seedSession(db, sessionID)

      const imgUri = yield* seedBlob(db, sessionID, mid("u1"), 1, "image/png", 12_000, { width: 800, height: 600 })
      const audBytes = 65_000
      const audUri = yield* seedBlob(db, sessionID, mid("u1"), 1, "audio/mpeg", audBytes)
      const vidBytes = 1_500_000
      const vidUri = yield* seedBlob(db, sessionID, mid("a1"), 2, "video/mp4", vidBytes)

      yield* insertMsg(db, sessionID, 1, mid("u1"), "user", {
        text: "Check media.",
        files: [
          { mime: "application/octet-stream", name: "skip.bin", data: b64("x"), source: { type: "inline" } },
          { mime: "image/png", name: "shot.png", uri: imgUri, source: { type: "inline" } },
          { mime: "audio/mpeg", name: "clip.mp3", uri: audUri, source: { type: "inline" } },
        ],
        time: { created: t0 },
      })
      yield* insertMsg(db, sessionID, 2, mid("a1"), "assistant", {
        agent: Agent.ID.make("build"),
        model: claudeRef,
        finish: "tool-calls",
        tokens: { input: 500, output: 40, reasoning: 0, cache: { read: 0, write: 0 } },
        content: [
          {
            type: "tool",
            id: "call_vid",
            name: "read",
            state: {
              status: "completed",
              input: { path: "demo.mp4" },
              content: [{ type: "file", mime: "video/mp4", name: "demo.mp4", uri: vidUri }],
            },
            time: { created: t0 + 1, ran: t0 + 2, completed: t0 + 3 },
          },
        ],
        time: { created: t0 + 1, completed: t0 + 4 },
      })
      yield* insertMsg(db, sessionID, 3, mid("a2"), "assistant", {
        agent: Agent.ID.make("build"),
        model: claudeRef,
        finish: "stop",
        tokens: { input: 600, output: 20, reasoning: 0, cache: { read: 4000, write: 0 } },
        content: [{ type: "text", text: "Looks good." }],
        time: { created: t0 + 5, completed: t0 + 6 },
      })

      const hydrateSpy = spyOn(SessionBlob, "hydrate")
      const [usage, raw] = yield* Effect.all([
        SessionContextUsage.get({ sessionID }),
        SessionContextUsage.raw({ sessionID }),
      ])
      expect(hydrateSpy).not.toHaveBeenCalled()
      hydrateSpy.mockRestore()
      Schema.decodeUnknownSync(SessionContextUsageSchema.Info)(usage)
      const expectedTokens =
        SessionCompaction.estimateMedia("image/png", Math.ceil((12_000 * 4) / 3)) +
        SessionCompaction.estimateMedia("audio/mpeg", Math.ceil((audBytes * 4) / 3)) +
        SessionCompaction.estimateMedia("video/mp4", Math.ceil((vidBytes * 4) / 3))
      expect(usage.media.count).toBe(3)
      expect(usage.media.bytes).toBe(12_000 + audBytes + vidBytes)
      expect(usage.media.dims).toEqual([{ width: 800, height: 600, mime: "image/png" }])
      expect(raw.parts.filter((p) => p.category === "media").reduce((s, p) => s + p.tokens, 0)).toBe(expectedTokens)
      expect(usage.buckets.find((b) => b.id === "media")?.tokens).toBeGreaterThan(0)
    }),
  )

  itDb.effect(
    "respects compaction boundary, hydrates keepID recent text, and matches live prompt toolsJson length",
    () =>
      Effect.gen(function* () {
        const { db } = yield* Database.Service
        const sessionID = sid("slim_live_comp")
        yield* seedSession(db, sessionID)

        yield* insertMsg(db, sessionID, 1, mid("old"), "user", {
          text: "Ancient pre-compaction message.",
          time: { created: t0 },
        })
        yield* insertMsg(db, sessionID, 2, mid("kept"), "user", {
          text: "Kept tail note for recent-context.",
          time: { created: t0 + 1 },
        })
        yield* insertMsg(db, sessionID, 3, mid("cmp"), "compaction", {
          status: "completed",
          reason: "auto",
          summary: "Earlier work completed.",
          metadata: { keepID: mid("kept") },
          time: { created: t0 + 2 },
        })
        yield* insertMsg(db, sessionID, 4, mid("u2"), "user", { text: "Continue.", time: { created: t0 + 3 } })

        const instrSource = Instructions.make({
          key: Instructions.Key.make("core/instructions"),
          codec: Schema.toCodecJson(Schema.String),
          read: Effect.succeed(
            "Instructions from: /home/dev/.config/opencode/AGENTS.md\nGlobal\n\nInstructions from: /project/AGENTS.md\nLocal",
          ),
          render: { initial: (v) => v, changed: (_p, v) => v },
        })
        const mockCtx = Layer.mock(SessionContext.Service, {
          request: {} as SessionContext.Interface["request"],
          select: (id) =>
            Effect.succeed({
              session: { id } as SessionSchema.Info,
              agent: {
                id: Agent.ID.make("build"),
                info: { id: Agent.ID.make("build"), name: "build", permissions: [] } as unknown as Agent.Info,
              } as SessionContext.Selection["agent"],
              instructions: instrSource,
              tools: {
                definitions: [
                  { type: "tool", name: "execute", description: "Run JS", inputSchema: { type: "object" } },
                  { type: "tool", name: "skill", description: "Load skill", inputSchema: { type: "object" } },
                ],
              } as unknown as Tool.Snapshot,
            }),
        })
        const env = Layer.mergeAll(
          mockCtx,
          Layer.succeed(Location.Service, Location.Service.of({ directory, project })),
          mockGlobal,
        )

        const [usage, raw] = yield* Effect.all([
          SessionContextUsage.get({ sessionID, includeText: true }),
          SessionContextUsage.raw({ sessionID, includePrompt: true }),
        ]).pipe(Effect.provide(env))

        expect(usage.compacted).toBe(true)
        expect(usage.compactionCount).toBe(1)
        expect(usage.prompt.source).toBe("live")
        expect(raw.parts.some((p) => p.ref?.messageID === mid("old"))).toBe(false)
        const cmpPart = raw.parts.find((p) => p.ref?.kind === "compaction")!
        expect(cmpPart.ref).toEqual({ kind: "compaction", messageID: mid("cmp") })
        expect(cmpPart.chars).toBeGreaterThan(
          "Earlier work completed.".length + "Kept tail note for recent-context.".length,
        )

        // Live instruction split into agents_global + agents_local
        expect(usage.buckets.some((b) => b.id === "agents_global")).toBe(true)
        expect(usage.buckets.some((b) => b.id === "agents_local")).toBe(true)

        // Tools RawPart chars matches exact serialized JSON array length
        const toolsPart = raw.parts.find((p) => p.slot === "tools")!
        expect(toolsPart.ref).toEqual({ kind: "tools" })
        expect(toolsPart.chars).toBe(toolsPart.text!.length)
      }),
  )

  itDb.effect("fails with Session.NotFoundError for unknown session", () =>
    Effect.gen(function* () {
      const err = yield* SessionContextUsage.get({ sessionID: sid("missing") }).pipe(Effect.flip)
      expect(err._tag).toBe("Session.NotFoundError")
    }),
  )

  itDb.effect(
    "ignores zero-usage assistant steps and preserves original indices across deduplicated inline media",
    () =>
      Effect.gen(function* () {
        const { db } = yield* Database.Service
        const sessionID = sid("slim_zero_dedupe")
        yield* seedSession(db, sessionID)
        const dupPng = "iVBORw0KGgo="
        const pdfData = "JVBERi0xLjQK"
        const u1a = yield* seedBlob(db, sessionID, mid("u1"), 1, "image/png", 2048, { width: 100, height: 100 })
        const u1b = yield* seedBlob(db, sessionID, mid("u1"), 1, "image/png", 4096, { width: 200, height: 200 })
        yield* insertMsg(db, sessionID, 1, mid("u1"), "user", {
          text: "compare @img.png @pasted.png",
          files: [
            {
              mime: "image/png",
              name: "img.png",
              data: dupPng,
              source: { type: "inline" },
              mention: { text: "@img.png", start: 8, end: 16 },
            },
            {
              mime: "image/png",
              name: "img.png",
              data: dupPng,
              source: { type: "inline" },
              mention: { text: "@img.png", start: 8, end: 16 },
            },
            { mime: "image/bmp", name: "skip.bmp", data: dupPng, source: { type: "inline" } },
            { mime: "application/pdf", name: "spec.pdf", data: pdfData, source: { type: "inline" } },
            {
              mime: "image/png",
              name: "pasted.png",
              uri: u1a,
              source: { type: "inline" },
              mention: { text: "@pasted.png", start: 17, end: 28 },
            },
            {
              mime: "image/png",
              name: "pasted.png",
              uri: u1b,
              source: { type: "inline" },
              mention: { text: "@pasted.png", start: 17, end: 28 },
            },
          ],
          time: { created: t0 },
        })
        yield* insertMsg(db, sessionID, 2, mid("a1"), "assistant", {
          agent: Agent.ID.make("build"),
          model: claudeRef,
          finish: "tool-calls",
          tokens: { input: 5000, output: 100, reasoning: 400, cache: { read: 0, write: 0 } },
          content: [
            { type: "reasoning", text: "" },
            { type: "text", text: "working" },
          ],
          time: { created: t0 + 1, completed: t0 + 2 },
        })
        // Zero-usage step (provider omitted usage): must NOT erase window.measured or emit a false negative delta.
        yield* insertMsg(db, sessionID, 3, mid("a2"), "assistant", {
          agent: Agent.ID.make("build"),
          model: claudeRef,
          finish: "stop",
          tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
          content: [{ type: "text", text: "done" }],
          time: { created: t0 + 3, completed: t0 + 4 },
        })

        const [usage, raw] = yield* Effect.all([
          SessionContextUsage.get({ sessionID }),
          SessionContextUsage.raw({ sessionID }),
        ])
        expect(usage.throughSeq).toBe(3)
        expect(usage.window.measured).toBe(5000)
        expect(usage.steps).toHaveLength(1)
        expect(usage.steps[0]!.seq).toBe(2)

        // 5 files attached: index 1 is an exact duplicate of index 0 (dropped); index 2 is spec.pdf;
        // indices 3 & 4 share @pasted.png mention but have distinct blob hashes (both kept).
        const mediaParts = raw.parts.filter((p) => p.category === "media")
        expect(mediaParts.map((p) => [p.ref?.index, p.title, p.meta])).toEqual([
          [0, "img.png", "image/png"],
          [3, "spec.pdf", "application/pdf"],
          [4, "pasted.png", "image/png"],
          [5, "pasted.png", "image/png"],
        ])
        expect(usage.media.count).toBe(4)
      }),
  )

  itDb.effect("applies session context hooks so pruned tool results and dropped messages reduce token estimates", () =>
    Effect.gen(function* () {
      const { db } = yield* Database.Service
      const sessionID = sid("slim_dcp_prune")
      yield* seedSession(db, sessionID)

      const bigOutput = Array.from({ length: 1200 }, (_, i) => `line ${i} lorem ipsum dolor sit amet`).join("\n")
      yield* insertMsg(db, sessionID, 1, mid("u_drop"), "user", {
        text: "drop-me ".repeat(500),
        time: { created: t0 },
      })
      yield* insertMsg(db, sessionID, 2, mid("u_keep"), "user", {
        text: "Run shell command.",
        time: { created: t0 + 1 },
      })
      yield* insertMsg(db, sessionID, 3, mid("a1"), "assistant", {
        agent: Agent.ID.make("build"),
        model: claudeRef,
        finish: "tool-calls",
        tokens: { input: 500, output: 40, reasoning: 0, cache: { read: 0, write: 0 } },
        content: [
          {
            type: "tool",
            id: "call_sh1",
            name: "shell",
            state: {
              status: "completed",
              input: { command: "cat big.log" },
              content: [{ type: "text", text: bigOutput }],
            },
            time: { created: t0 + 2, ran: t0 + 3, completed: t0 + 4 },
          },
        ],
        time: { created: t0 + 2, completed: t0 + 5 },
      })
      yield* insertMsg(db, sessionID, 4, mid("a2"), "assistant", {
        agent: Agent.ID.make("build"),
        model: claudeRef,
        finish: "stop",
        tokens: { input: 650, output: 20, reasoning: 0, cache: { read: 0, write: 0 } },
        content: [{ type: "text", text: "Done." }],
        time: { created: t0 + 6, completed: t0 + 7 },
      })

      const baseline = yield* SessionContextUsage.get({ sessionID })
      const baselineShell = baseline.buckets.find((b) => b.id === "shell")!.tokens
      expect(baselineShell).toBeGreaterThan(5000)

      let sawReadOnly = false
      const hookedEnv = Layer.mergeAll(
        Layer.succeed(Location.Service, Location.Service.of({ directory, project })),
        mockGlobal,
        LayerNode.compile(PluginHooks.node),
      )

      const [usage, raw] = yield* Effect.gen(function* () {
        const hooks = yield* PluginHooks.Service
        yield* hooks.register("session", "context", (event) =>
          Effect.gen(function* () {
            sawReadOnly = yield* PluginHooks.ReadOnly
            event.messages = event.messages
              .filter((m) => m.id !== mid("u_drop"))
              .map((m) =>
                m.role === "tool"
                  ? {
                      ...m,
                      content: m.content.map((p) =>
                        p.type === "tool-result" ? { ...p, result: { type: "text" as const, value: "[pruned]" } } : p,
                      ),
                    }
                  : m,
              )
          }),
        )
        return yield* Effect.all([SessionContextUsage.get({ sessionID }), SessionContextUsage.raw({ sessionID })])
      }).pipe(Effect.scoped, Effect.provide(hookedEnv))

      expect(sawReadOnly).toBe(true)
      const prunedShell = usage.buckets.find((b) => b.id === "shell")!.tokens
      expect(prunedShell).toBeLessThan(100)
      expect(usage.estimatedTotal).toBeLessThan(baseline.estimatedTotal - 5000)
      expect(usage.window.measured).toBe(650)
      expect(usage.steps).toHaveLength(2)
      expect(raw.parts.some((p) => p.ref?.messageID === mid("u_drop"))).toBe(false)
      // Default get()/raw() must not leak prompt text even though hooks received system text.
      expect(usage.prompt.system.every((s) => s.text === undefined)).toBe(true)
      expect(usage.prompt.tools.every((t) => t.text === undefined)).toBe(true)
      expect(raw.parts.every((p) => p.text === undefined)).toBe(true)
      for (const b of usage.buckets) {
        for (const it of b.items) {
          if (!it.ref) continue
          expect(raw.parts.some((p) => JSON.stringify(p.ref) === JSON.stringify(it.ref))).toBe(true)
        }
      }
    }),
  )

  itDb.effect(
    "handles partial pruning without delta upscaling, cloned system messages, split messages, inserted messages, mismatched locations, and hook defects",
    () =>
      Effect.gen(function* () {
        const { db } = yield* Database.Service
        const sessionID = sid("slim_hook_edge")
        yield* seedSession(db, sessionID)

        yield* insertMsg(db, sessionID, 1, mid("u1"), "user", { text: "Hello.", time: { created: t0 } })
        yield* insertMsg(db, sessionID, 2, mid("sys1"), "system", {
          text: "<system-update>" + "mcp-info ".repeat(200) + "</system-update>",
          metadata: { instructionSources: ["core/mcp-guidance"] },
          time: { created: t0 + 1 },
        })
        yield* insertMsg(db, sessionID, 3, mid("a1"), "assistant", {
          agent: Agent.ID.make("build"),
          model: claudeRef,
          finish: "tool-calls",
          tokens: { input: 200, output: 20, reasoning: 0, cache: { read: 0, write: 0 } },
          content: [
            {
              type: "tool",
              id: "call_part",
              name: "shell",
              state: {
                status: "completed",
                input: { command: "cat part.log" },
                content: [{ type: "text", text: "x".repeat(35_000) }],
              },
              time: { created: t0 + 2, ran: t0 + 3, completed: t0 + 4 },
            },
          ],
          time: { created: t0 + 2, completed: t0 + 5 },
        })
        // Historical delta is +10,000 (measured before partial pruning to ~4,000 tokens, ratio ~2.5).
        yield* insertMsg(db, sessionID, 4, mid("a2"), "assistant", {
          agent: Agent.ID.make("build"),
          model: claudeRef,
          finish: "stop",
          tokens: { input: 10_200, output: 10, reasoning: 0, cache: { read: 0, write: 0 } },
          content: [{ type: "text", text: "Hi." }],
          time: { created: t0 + 6, completed: t0 + 7 },
        })

        const env = Layer.mergeAll(
          Layer.succeed(Location.Service, Location.Service.of({ directory, project })),
          mockGlobal,
          LayerNode.compile(PluginHooks.node),
        )

        const [usage, raw] = yield* Effect.gen(function* () {
          const hooks = yield* PluginHooks.Service
          yield* hooks.register("session", "context", (event) =>
            Effect.sync(() => {
              const mapped = event.messages.flatMap((m) => {
                if (m.id === mid("u1"))
                  return [
                    m,
                    {
                      id: mid("u1"),
                      role: "user" as const,
                      content: [{ type: "text" as const, text: "split ".repeat(40) }],
                    },
                  ]
                if (m.role === "system")
                  return [{ ...m, content: [{ type: "text" as const, text: "<system-update>short</system-update>" }] }]
                if (m.role === "tool")
                  return [
                    {
                      ...m,
                      content: m.content.map((p) =>
                        p.type === "tool-result"
                          ? { ...p, result: { type: "text" as const, value: "y".repeat(14_000) } }
                          : p,
                      ),
                    },
                  ]
                return [m]
              })
              event.messages = [{ role: "user", content: [{ type: "text", text: "injected ".repeat(100) }] }, ...mapped]
            }),
          )
          return yield* Effect.all([SessionContextUsage.get({ sessionID }), SessionContextUsage.raw({ sessionID })])
        }).pipe(Effect.scoped, Effect.provide(env))

        // Partial pruning (~4k tokens) must not be upscaled back to historical 10k delta.
        const shellTok = usage.buckets.find((b) => b.id === "shell")!.tokens
        expect(shellTok).toBeGreaterThan(3500)
        expect(shellTok).toBeLessThan(5000)

        // Cloned id-less system message keeps its mcp bucket and ItemRef while shrinking.
        const sysPart = raw.parts.find((p) => p.ref?.messageID === mid("sys1"))
        expect(sysPart?.category).toBe("mcp")
        expect(sysPart?.chars).toBe("<system-update>short</system-update>".length)

        // Both the leading inserted message and the split second message of u1 are counted with contiguous wire indices.
        const messageParts = raw.parts.filter((p) => p.slot === "messages")
        expect(messageParts[0]?.wire).toBe("messages[0]")
        expect(messageParts[0]?.ref).toBeUndefined()
        expect(messageParts[0]?.tokens).toBeGreaterThan(100)
        expect(messageParts.some((p) => p.wire === "messages[2]" && p.ref === undefined && p.tokens > 40)).toBe(true)
        expect(usage.buckets.find((b) => b.id === "chat")!.tokens).toBeGreaterThan(150)

        // Mismatched location must not run hooks.
        let invokedOnOtherLocation = false
        const otherDir = AbsolutePath.make("/other-project")
        const otherEnv = Layer.mergeAll(
          Layer.succeed(
            Location.Service,
            Location.Service.of({
              directory: otherDir,
              project: { id: Project.ID.global, directory: otherDir, canonical: otherDir },
            }),
          ),
          mockGlobal,
          LayerNode.compile(PluginHooks.node),
        )
        yield* Effect.gen(function* () {
          const hooks = yield* PluginHooks.Service
          yield* hooks.register("session", "context", () =>
            Effect.sync(() => {
              invokedOnOtherLocation = true
            }),
          )
          yield* SessionContextUsage.get({ sessionID })
        }).pipe(Effect.scoped, Effect.provide(otherEnv))
        expect(invokedOnOtherLocation).toBe(false)

        // Defect in a hook falls back safely to unhooked estimates.
        const fallback = yield* Effect.gen(function* () {
          const hooks = yield* PluginHooks.Service
          yield* hooks.register("session", "context", () => Effect.die(new Error("boom")))
          return yield* SessionContextUsage.get({ sessionID })
        }).pipe(Effect.scoped, Effect.provide(env))
        expect(fallback.window.measured).toBe(10_200)
        expect(fallback.estimatedTotal).toBeGreaterThan(0)
      }),
  )
})
