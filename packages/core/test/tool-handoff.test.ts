import { describe, expect } from "bun:test"
import { DateTime, Effect, Layer } from "effect"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { Permission } from "@opencode/core/permission"
import { Project } from "@opencode/core/project"
import { Session } from "@opencode/core/session"
import { SessionMessage } from "@opencode/core/session/message"
import { Tool } from "@opencode/core/tool"
import { HandoffTool } from "@opencode/core/tool/plugin/handoff"
import { Location } from "@opencode/schema/location"
import { AbsolutePath } from "@opencode/core/schema"
import { Money } from "@opencode/schema/money"
import { SessionInbox } from "@opencode/schema/session-inbox"
import { testEffect } from "./lib/effect"
import { permissionLayer } from "./lib/permission"
import { executeTool, registerToolPlugin, toolIdentity, toolNodeReplacements } from "./lib/tool"

const mainID = Session.ID.make("ses_handoff_main")
const threadID = Session.ID.make("ses_handoff_thread")
const assertions: Array<{ readonly input: Permission.AssertInput; readonly options?: Permission.AssertOptions }> = []
const sent: Array<Parameters<Session.Interface["synthetic"]>[0]> = []

const info = (id: Session.ID, created: number, side: boolean) =>
  Session.Info.make({
    id,
    projectID: Project.ID.global,
    cost: Money.USD.make(0),
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    time: { created: DateTime.makeUnsafe(created), updated: DateTime.makeUnsafe(created) },
    location: Location.Ref.make({ directory: AbsolutePath.make("/project") }),
    ...(side
      ? {
          fork: {
            sessionID: mainID,
            boundary: { type: "through", messageID: SessionMessage.ID.make("msg_copied") },
          },
        }
      : {}),
  })

const user = (id: string, text: string, created: number) =>
  SessionMessage.User.make({ id: SessionMessage.ID.make(id), text, time: { created: DateTime.makeUnsafe(created) } })

const sessions = Layer.mock(Session.Service, {
  revert: { stage: () => Effect.die("unused"), clear: () => Effect.die("unused"), commit: () => Effect.die("unused") },
  get: (id) => Effect.succeed(id === threadID ? info(threadID, 2_000, true) : info(mainID, 1_000, false)),
  sideParent: (id) => Effect.succeed(id === threadID ? mainID : undefined),
  messages: () =>
    Effect.succeed([
      user("msg_copied_question", "Copied from the main session", 1_500),
      user("msg_side", "Rename it to render", 2_500),
    ]),
  synthetic: (input) =>
    Effect.sync(() => {
      sent.push(input)
      return SessionInbox.Synthetic.make({
        id: SessionMessage.ID.make("msg_handoff"),
        sessionID: input.sessionID,
        time: { created: DateTime.makeUnsafe(3_000) },
        type: "synthetic",
        delivery: input.delivery ?? "steer",
        payload: { text: input.text, description: input.description, metadata: input.metadata },
      })
    }),
})

const handoffNode = makeLocationNode({
  name: "test/handoff-tool-plugin",
  layer: Layer.effectDiscard(registerToolPlugin(HandoffTool.Plugin)),
  deps: [Tool.node, Permission.node, Session.node],
})

const it = testEffect(
  AppNodeBuilder.build(LayerNode.group([Tool.node, handoffNode]), [
    ...toolNodeReplacements(
      permissionLayer({
        assert: (input, options) => Effect.sync(() => void assertions.push({ input, options })),
      }),
    ),
    Session.node.replace(sessions),
  ]),
)

const call = (sessionID: Session.ID) =>
  Effect.gen(function* () {
    const registry = yield* Tool.Service
    return yield* executeTool(registry, {
      sessionID,
      ...toolIdentity,
      call: {
        type: "tool-call",
        id: "call-handoff",
        name: HandoffTool.name,
        input: { message: "Rename foo to render" },
      },
    })
  })

describe("HandoffTool", () => {
  it.effect("asks, then queues the message on the main session with the thread's own questions as the authority", () =>
    Effect.gen(function* () {
      assertions.length = 0
      sent.length = 0
      expect(yield* call(threadID)).toMatchObject({ status: "completed", output: { sent: true } })

      expect(assertions.map((item) => ({ action: item.input.action, options: item.options }))).toEqual([
        { action: "handoff", options: { explicit: true } },
      ])
      expect(sent).toHaveLength(1)
      expect(sent[0]).toMatchObject({
        sessionID: mainID,
        delivery: "queue",
        metadata: { source: "btw", sideID: threadID },
      })
      expect(sent[0]?.text).toContain("<user-messages>\nRename it to render\n</user-messages>")
      expect(sent[0]?.text).toContain("<handoff>\nRename foo to render\n</handoff>")
      expect(sent[0]?.text).not.toContain("Copied from the main session")
    }),
  )

  it.effect("fails outside a side thread without asking", () =>
    Effect.gen(function* () {
      assertions.length = 0
      sent.length = 0

      expect(yield* call(mainID)).toMatchObject({ status: "error" })
      expect(assertions).toEqual([])
      expect(sent).toEqual([])
    }),
  )

  it.effect("stays hidden when a deny is followed by a blanket allow", () =>
    Effect.gen(function* () {
      const registry = yield* Tool.Service
      const names = (rules: Permission.Ruleset) =>
        registry
          .snapshot(Permission.Policy.fromRules(rules))
          .pipe(Effect.map((snapshot) => snapshot.definitions.map((item) => item.name)))

      expect(
        yield* names([
          { action: "handoff", resource: "*", effect: "deny" },
          { action: "*", resource: "*", effect: "allow" },
        ]),
      ).not.toContain("handoff")
      expect(
        yield* names([
          { action: "handoff", resource: "*", effect: "deny" },
          { action: "handoff", resource: "*", effect: "allow" },
        ]),
      ).toContain("handoff")
      expect(
        yield* names([
          { action: "handoff", resource: "*", effect: "deny" },
          { action: "*", resource: "*", effect: "ask" },
        ]),
      ).toContain("handoff")
    }),
  )
})
