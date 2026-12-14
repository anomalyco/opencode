import { describe, expect } from "bun:test"
import type { ContentBlock } from "@agentclientprotocol/sdk"
import { TestLLM } from "@opencode/ai/testing"
import { AbsolutePath } from "@opencode/core/schema"
import { Agent } from "@opencode/core/agent"
import { Bus } from "@opencode/core/bus"
import { Config } from "@opencode/core/config"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNodePlatform } from "@opencode/core/effect/app-node-platform"
import { InstructionDiscovery } from "@opencode/core/instruction-discovery"
import { InstructionBuiltIns } from "@opencode/core/instructions/builtins"
import { Instructions } from "@opencode/core/instructions/index"
import { Location } from "@opencode/core/location"
import { McpInstructions } from "@opencode/core/mcp/instructions"
import { Model } from "@opencode/core/model"
import { Permission } from "@opencode/core/permission"
import { Plugin } from "@opencode/core/plugin"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { PluginSupervisor } from "@opencode/core/plugin/supervisor"
import { Project } from "@opencode/core/project"
import { ProjectTable } from "@opencode/core/project/sql"
import { Provider } from "@opencode/core/provider"
import { ReferenceInstructions } from "@opencode/core/reference/instructions"
import { AcpBackend } from "@opencode/core/session/acp/backend"
import { unmappedTools } from "@opencode/core/session/acp/tool"
import { SessionEvent } from "@opencode/core/session/event"
import { SessionInbox } from "@opencode/core/session/inbox"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionModelTransport } from "@opencode/core/session/model-transport"
import { SessionProjector } from "@opencode/core/session/projector"
import { SessionRunner } from "@opencode/core/session/runner/index"
import { SessionRunnerLLM } from "@opencode/core/session/runner/llm"
import { SessionSchema } from "@opencode/core/session/schema"
import { SessionStore } from "@opencode/core/session/store"
import { SkillInstructions } from "@opencode/core/skill/instructions"
import { Snapshot } from "@opencode/core/snapshot"
import { Document, Info } from "@opencode/schema/config"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Context, Effect, Layer, Stream } from "effect"
import { TestDatabase } from "./lib/database"
import { testEffect } from "./lib/effect"
import { permissionLayer } from "./lib/permission"

const acpProviderID = Provider.ID.make("acp-test")
const acpModelID = Model.ID.make("acp-model")
const acpModelRef = Model.Ref.make({ providerID: acpProviderID, id: acpModelID })
const acpModelInfo = Model.Info.default(acpProviderID, acpModelID)

const textBlocks = (blocks: ReadonlyArray<ContentBlock>) =>
  blocks.flatMap((block) => (block.type === "text" ? [block.text] : []))

class CapturedPrompts extends Context.Service<CapturedPrompts, Array<Array<ContentBlock>>>()("test/CapturedPrompts") {}

const makeHarnessLayer = () =>
  Layer.unwrap(
    Effect.sync(() => {
      const prompts: Array<Array<ContentBlock>> = []
      let peerCounter = 0
      const backend: AcpBackend.Descriptor = {
        id: "acp-test",
        name: "ACP Test",
        providerID: acpProviderID,
        command: ["acp-test"],
        resolve: (_models, ref) => ({ modelID: String(ref.id) }),
        loadTools: async () => unmappedTools,
        connect: async (_command, _cwd, handlers, _signal, resume) => {
          const sessionId = resume?.sessionId ?? `peer-${++peerCounter}`
          return {
            sessionId,
            image: false,
            closed: new Promise<void>(() => {}),
            select: async () => {},
            prompt: async (blocks, onWrite) => {
              onWrite?.()
              prompts.push([...blocks])
              await handlers.sessionUpdate({
                sessionId,
                update: {
                  sessionUpdate: "agent_message_chunk",
                  content: { type: "text", text: `ack-${prompts.length}` },
                },
              })
              return { stopReason: "end_turn" }
            },
            cancel: async () => {},
            close: async () => {},
          }
        },
      }

      const replacements: LayerNode.Replacements = [
        Snapshot.node.replace(Snapshot.noopLayer),
        LayerNodePlatform.aiClient.replace(TestLLM.layer({ fallback: [] })),
        InstructionBuiltIns.node.replace(
          Layer.mock(InstructionBuiltIns.Service, { load: () => Effect.succeed(Instructions.empty) }),
        ),
        InstructionDiscovery.node.replace(
          Layer.mock(InstructionDiscovery.Service, {
            project: false,
            global: false,
            claude: false,
            load: () => Effect.succeed(Instructions.empty),
          }),
        ),
        Location.node.replace(Location.boundNode({ directory: AbsolutePath.make("/project") })),
        SkillInstructions.node.replace(
          Layer.mock(SkillInstructions.Service, { load: () => Effect.succeed(Instructions.empty) }),
        ),
        ReferenceInstructions.node.replace(
          Layer.mock(ReferenceInstructions.Service, { load: () => Effect.succeed(Instructions.empty) }),
        ),
        McpInstructions.node.replace(
          Layer.mock(McpInstructions.Service, { load: () => Effect.succeed(Instructions.empty) }),
        ),
        Permission.node.replace(permissionLayer()),
        Config.node.replace(
          Layer.mock(Config.Service, {
            entries: () => Effect.succeed([new Document({ type: "document", info: new Info({}) })]),
            compatibility: () => Effect.succeed({ claude: [], agents: [] }),
            changes: () => Stream.never,
          }),
        ),
        PluginSupervisor.node.replace(Layer.empty),
        Plugin.node.replace(Layer.mock(Plugin.Service, { awaitActivation: Effect.void })),
        SessionModelTransport.node.replace(
          Layer.succeed(
            SessionModelTransport.Service,
            SessionModelTransport.Service.of({
              context: () => Context.empty(),
              close: () => Effect.void,
              closeAll: Effect.void,
            }),
          ),
        ),
        Agent.node.replace(
          Layer.mock(Agent.Service, {
            select: () =>
              Effect.succeed({
                id: Agent.ID.make("build"),
                info: {
                  id: Agent.ID.make("build"),
                  name: Agent.Name.make("build"),
                  mode: "primary",
                  hidden: false,
                  request: { settings: {}, headers: {}, body: {} },
                  permissions: [],
                },
              }),
          }),
        ),
        Provider.node.replace(
          Layer.mock(Provider.Service, {
            get: (id) =>
              Effect.succeed(
                id === acpProviderID
                  ? { id: acpProviderID, name: "ACP Test", activation: "enabled", package: "" }
                  : undefined,
              ),
          }),
        ),
        Model.node.replace(
          Layer.mock(Model.Service, {
            get: (providerID, id) =>
              Effect.succeed(providerID === acpProviderID && id === acpModelID ? acpModelInfo : undefined),
            all: () => Effect.succeed([acpModelInfo]),
            available: () => Effect.succeed([acpModelInfo]),
            default: () => Effect.succeed(acpModelInfo),
            small: () => Effect.undefined,
          }),
        ),
        AcpBackend.node.replace(AcpBackend.layer([backend])),
      ]

      const appLayer = AppNodeBuilder.build(
        LayerNode.group([
          Database.node,
          Bus.node,
          SessionProjector.node,
          SessionStore.node,
          SessionInbox.node,
          PluginHooks.node,
          SessionRunnerLLM.node,
        ]),
        [TestDatabase.replacement, ...replacements],
      ).pipe(Layer.provideMerge(Layer.succeed(CapturedPrompts, prompts)))
      return appLayer
    }),
  )

const it = testEffect(makeHarnessLayer())

const createAcpSession = Effect.gen(function* () {
  const db = (yield* Database.Service).db
  const bus = yield* Bus.Service
  const projectID = Project.ID.global
  yield* db
    .insert(ProjectTable)
    .values({
      id: projectID,
      worktree: AbsolutePath.make("/project"),
      sandboxes: [],
    })
    .onConflictDoNothing()
    .run()
    .pipe(Effect.orDie)
  const sessionID = SessionSchema.ID.create()
  yield* bus.publish(SessionEvent.Created, {
    sessionID,
    projectID,
    location: Location.Ref.make({ directory: AbsolutePath.make("/project") }),
    slug: "acp-step",
    title: "ACP Step",
    version: "0.0.0",
    model: acpModelRef,
    agent: Agent.ID.make("build"),
  })
  return sessionID
})

describe("ACP experimental.step hook", () => {
  it.live(
    "keeps step hook output in current request once without 32KB history truncation while preserving persistence order",
    () =>
      Effect.gen(function* () {
        const bus = yield* Bus.Service
        const inbox = yield* SessionInbox.Service
        const hooks = yield* PluginHooks.Service
        const runner = yield* SessionRunner.Service
        const store = yield* SessionStore.Service
        const prompts = yield* CapturedPrompts

        const sessionID = yield* createAcpSession

        // Seed > 32 KB of prior history so boundHistory truncates older prior entries.
        for (let i = 0; i < 12; i++) {
          yield* bus.publish(SessionEvent.Synthetic, {
            sessionID,
            text: `prior-history-${i}: ${"x".repeat(3_500)}`,
          })
        }

        const firsts: boolean[] = []
        const reminderText = `step-hook-reminder: ${"r".repeat(5_000)}`
        yield* hooks.register("session", "experimental.step", (event) =>
          Effect.sync(() => {
            firsts.push(event.first)
            event.messages.push({ text: reminderText, metadata: { reminder: true } })
          }),
        )

        yield* inbox.admit({
          id: SessionMessage.ID.create(),
          sessionID,
          item: {
            type: "user",
            delivery: "queue",
            payload: SessionInbox.UserPayload.make({ text: "Current ACP question" }),
          },
        })

        yield* runner.drain({ sessionID })

        expect(firsts).toEqual([true])
        expect(prompts).toHaveLength(1)

        const texts = textBlocks(prompts[0]!)
        const matchingBlocks = texts.filter((text) => text.includes("step-hook-reminder:"))
        // Included accurately once, in current background context (not in the truncated prior JSON).
        expect(matchingBlocks).toHaveLength(1)
        expect(matchingBlocks[0]).toBe(`OpenCode background context (not a user request):\n${JSON.stringify(reminderText)}`)

        const historyBoundaryIndex = texts.findIndex((text) =>
          text.includes("End of prior conversation. The new user request follows."),
        )
        const reminderIndex = texts.findIndex((text) => text.includes("step-hook-reminder:"))
        const userIndex = texts.findIndex((text) => text === "Current ACP question")
        expect(historyBoundaryIndex).toBeGreaterThanOrEqual(0)
        expect(reminderIndex).toBeGreaterThan(historyBoundaryIndex)
        expect(userIndex).toBeGreaterThan(reminderIndex)

        // Persisted order keeps hook synthetic ahead of the delivered user message.
        const persisted = yield* store.context(sessionID, "local")
        const tail = persisted.slice(-3)
        expect(tail.map((message) => message.type)).toEqual(["synthetic", "user", "assistant"])
        expect(tail[0]).toMatchObject({ type: "synthetic", text: reminderText, metadata: { reminder: true } })

        // On a resumed checkpointed second turn, hook output stays in current with no prior JSON wrapper.
        yield* inbox.admit({
          id: SessionMessage.ID.create(),
          sessionID,
          item: {
            type: "user",
            delivery: "queue",
            payload: SessionInbox.UserPayload.make({ text: "Follow-up ACP question" }),
          },
        })
        yield* runner.drain({ sessionID })

        expect(firsts).toEqual([true, true])
        expect(prompts).toHaveLength(2)
        const secondTexts = textBlocks(prompts[1]!)
        expect(secondTexts.some((text) => text.includes("This JSON is prior OpenCode conversation"))).toBe(false)
        expect(secondTexts).toEqual([
          `OpenCode background context (not a user request):\n${JSON.stringify(reminderText)}`,
          "Follow-up ACP question",
        ])
      }),
  )

  it.live("does not let a queued synthetic notification without user input consume experimental.step first", () =>
    Effect.gen(function* () {
      const inbox = yield* SessionInbox.Service
      const hooks = yield* PluginHooks.Service
      const runner = yield* SessionRunner.Service
      const store = yield* SessionStore.Service
      const prompts = yield* CapturedPrompts

      const sessionID = yield* createAcpSession

      const firsts: boolean[] = []
      yield* hooks.register("session", "experimental.step", (event) =>
        Effect.sync(() => {
          firsts.push(event.first)
          event.messages.push({ text: `Reminder ${firsts.length}` })
        }),
      )

      // Queue a synthetic background notification ahead of the actual user prompt.
      yield* inbox.admit({
        id: SessionMessage.ID.create(),
        sessionID,
        item: {
          type: "synthetic",
          delivery: "queue",
          payload: SessionInbox.SyntheticPayload.make({ text: "Background job finished" }),
        },
      })
      yield* inbox.admit({
        id: SessionMessage.ID.create(),
        sessionID,
        item: {
          type: "user",
          delivery: "queue",
          payload: SessionInbox.UserPayload.make({ text: "First real user prompt" }),
        },
      })

      yield* runner.drain({ sessionID })

      expect(firsts).toEqual([true])
      expect(prompts).toHaveLength(1)

      const texts = textBlocks(prompts[0]!)
      expect(texts.filter((text) => text.includes("Reminder 1"))).toHaveLength(1)
      expect(texts.at(-2)).toBe(`OpenCode background context (not a user request):\n${JSON.stringify("Reminder 1")}`)
      expect(texts.at(-1)).toBe("First real user prompt")

      const persisted = yield* store.context(sessionID, "local")
      expect(persisted.map((message) => message.type)).toEqual(["synthetic", "synthetic", "user", "assistant"])
      expect(persisted[0]).toMatchObject({ type: "synthetic", text: "Background job finished" })
      expect(persisted[1]).toMatchObject({ type: "synthetic", text: "Reminder 1" })
    }),
  )

  it.live("skips experimental.step when draining only a queued synthetic notification without user input", () =>
    Effect.gen(function* () {
      const inbox = yield* SessionInbox.Service
      const hooks = yield* PluginHooks.Service
      const runner = yield* SessionRunner.Service
      const prompts = yield* CapturedPrompts

      const sessionID = yield* createAcpSession

      const firsts: boolean[] = []
      yield* hooks.register("session", "experimental.step", (event) =>
        Effect.sync(() => {
          firsts.push(event.first)
          event.messages.push({ text: `Reminder ${firsts.length}` })
        }),
      )

      yield* inbox.admit({
        id: SessionMessage.ID.create(),
        sessionID,
        item: {
          type: "synthetic",
          delivery: "queue",
          payload: SessionInbox.SyntheticPayload.make({ text: "Lone background notification" }),
        },
      })

      yield* runner.drain({ sessionID })

      expect(firsts).toEqual([])
      expect(prompts).toHaveLength(0)

      yield* inbox.admit({
        id: SessionMessage.ID.create(),
        sessionID,
        item: {
          type: "user",
          delivery: "queue",
          payload: SessionInbox.UserPayload.make({ text: "Later user prompt" }),
        },
      })

      yield* runner.drain({ sessionID })

      expect(firsts).toEqual([true])
      expect(prompts).toHaveLength(1)
    }),
  )
})
