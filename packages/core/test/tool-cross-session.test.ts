import { describe, expect } from "bun:test"
import { Message } from "@opencode/ai/effect"
import { Agent } from "@opencode/core/agent"
import { Bus } from "@opencode/core/bus"
import { Config } from "@opencode/core/config"
import { Database } from "@opencode/core/database/database"
import { Location } from "@opencode/core/location"
import { Permission } from "@opencode/core/permission"
import { PlanPlugin } from "@opencode/core/plugin/plan"
import { Plugin } from "@opencode/core/plugin"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { PluginHost } from "@opencode/core/plugin/host"
import { Provider } from "@opencode/core/provider"
import { Session } from "@opencode/core/session"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionInbox } from "@opencode/core/session/inbox"
import { Tool } from "@opencode/core/tool"
import { CrossSessionTools } from "@opencode/core/tool/plugin/cross-session"
import { Document, Info } from "@opencode/schema/config"
import { ConfigExperimental } from "@opencode/schema/config/experimental"
import { Model } from "@opencode/schema/model"
import { Deferred, Effect, Fiber, Schema } from "effect"
import { tmpdirScoped } from "./fixture/tmpdir"
import { testEffect } from "./lib/effect"
import { executeTool, toolIdentity } from "./lib/tool"
import { makePluginTestLayer } from "./plugin/fixture"

const it = testEffect(makePluginTestLayer(null, undefined, [SessionExecution.node.replace(SessionExecution.noopLayer)]))

const setup = Effect.gen(function* () {
  const agents = yield* Agent.Service
  const sessions = yield* Session.Service
  const registry = yield* Tool.Service
  yield* CrossSessionTools.Plugin.effect(yield* PluginHost.make(yield* Plugin.Service, "test"))
  yield* agents.transform((editor) => editor.update(Agent.defaultID, (agent) => void (agent.mode = "primary")))
  const location = yield* Location.Service
  const root = (agent = Agent.defaultID) =>
    sessions.create({ location: Location.Ref.make({ directory: location.directory }), agent })
  const child = (parentID: Session.ID) => sessions.create({ parentID })
  // Runs a Code Mode call from `sessionID` and returns its result, or the error message it threw.
  const run = (sessionID: Session.ID, code: string, agent = Agent.defaultID) =>
    executeTool(registry, {
      sessionID,
      ...toolIdentity,
      agent,
      call: {
        type: "tool-call",
        id: "call-cross-session",
        name: "execute",
        input: { code: `try { return await ${code} } catch (error) { return error.message }` },
      },
    }).pipe(
      Effect.map(
        (result) =>
          (result.status === "completed" ? result.content : undefined)
            ?.map((part) => (part.type === "text" ? part.text : ""))
            .join("") ?? "",
      ),
    )
  return { root, child, run }
})

describe("cross-session tools", () => {
  it.effect("create delivers its prompt with the calling session as the origin", () =>
    Effect.gen(function* () {
      const { root, run } = yield* setup
      const db = (yield* Database.Service).db
      const caller = yield* root()
      const directory = (yield* tmpdirScoped()).path
      const created = JSON.parse(
        yield* run(caller.id, `tools.opencode.session.create(${JSON.stringify({ directory, prompt: "hi" })})`),
      )
      const sessions = yield* Session.Service
      expect(created.directory).toBe(directory)
      expect((yield* sessions.get(created.sessionID)).parentID).toBeUndefined()
      expect(yield* SessionInbox.list(db, created.sessionID)).toMatchObject([
        { payload: { metadata: { [CrossSessionTools.originKey]: { sessionID: caller.id } } } },
      ])
    }),
  )

  for (const action of ["external_directory", "opencode_session_create"]) {
    it.effect(`create enforces managed ${action} policy before creating or prompting`, () =>
      Effect.gen(function* () {
        const { root, run } = yield* setup
        const sessions = yield* Session.Service
        const config = yield* Config.Test
        const caller = yield* root()
        yield* config.setEntries([
          new Document({
            type: "document",
            info: Schema.decodeUnknownSync(Info)({
              policies: [{ action: "tool.use", resource: action + ":*", effect: "deny" }],
            }),
          }),
        ])
        const count = (yield* sessions.list()).data.length
        const input = { directory: (yield* tmpdirScoped()).path, prompt: "hi" }
        expect(yield* run(caller.id, `tools.opencode.session.create(${JSON.stringify(input)})`)).toContain(
          "Blocked by configuration policy",
        )
        expect((yield* sessions.list()).data).toHaveLength(count)
        if (action === "external_directory") {
          expect(JSON.parse(yield* run(caller.id, "tools.opencode.session.create({})")).directory).toBe(
            caller.location.directory,
          )
        }
      }),
    )
  }

  it.effect("create waits for approval before admitting the initial prompt", () =>
    Effect.gen(function* () {
      const { root, run } = yield* setup
      const agents = yield* Agent.Service
      yield* agents.transform((editor) =>
        editor.update(Agent.defaultID, (agent) => {
          agent.permissions.push({ action: "opencode_session_create", resource: "*", effect: "ask" })
        }),
      )
      const caller = yield* root()
      const sessions = yield* Session.Service
      const count = (yield* sessions.list()).data.length
      const bus = yield* Bus.Service
      const permission = yield* Permission.Service
      const asked = yield* Deferred.make<Permission.Request>()
      const unsubscribe = yield* bus.listen((event) =>
        event.type === Permission.Event.Asked.type
          ? Deferred.succeed(asked, event.data as Permission.Request).pipe(Effect.asVoid)
          : Effect.void,
      )
      yield* Effect.addFinalizer(() => unsubscribe)
      const fiber = yield* run(caller.id, 'tools.opencode.session.create({ prompt: "hi" })').pipe(Effect.forkScoped)
      const request = yield* Deferred.await(asked)
      expect(request).toMatchObject({ sessionID: caller.id, action: "opencode_session_create" })
      expect((yield* sessions.list()).data).toHaveLength(count)
      yield* permission.reply({ requestID: request.id, reply: "once" })
      expect(JSON.parse(yield* Fiber.join(fiber)).directory).toBe(caller.location.directory)
    }),
  )

  it.effect("create keeps plan read-only whether plan is the requesting or selected agent", () =>
    Effect.gen(function* () {
      const { root, run } = yield* setup
      const plugin = yield* Plugin.Service
      yield* PlanPlugin.Plugin.effect(yield* PluginHost.make(plugin, "plan"))
      const permission = yield* Permission.Service
      const sessions = yield* Session.Service
      const plan = Agent.ID.make("plan")
      for (const [source, destination] of [
        [plan, Agent.defaultID],
        [Agent.defaultID, plan],
      ] as const) {
        const caller = yield* root(source)
        const created = JSON.parse(
          yield* run(caller.id, `tools.opencode.session.create({agent: "${destination}"})`, source),
        )
        yield* sessions.setMetadata({ sessionID: created.sessionID, metadata: { label: "review" } })
        expect(
          yield* permission
            .assertNotDenied({ sessionID: created.sessionID, action: "edit", resources: ["source.ts"] })
            .pipe(Effect.flip),
        ).toBeInstanceOf(Permission.BlockedError)
      }
    }),
  )

  it.effect("create refuses an agent that can't run a session", () =>
    Effect.gen(function* () {
      const { root, run } = yield* setup
      const caller = yield* root()
      expect(yield* run(caller.id, `tools.opencode.session.create({ agent: "compaction" })`)).toContain(
        "Agent compaction can't run a session.",
      )
    }),
  )

  it.effect("prompt delivers to the caller itself and to a subagent", () =>
    Effect.gen(function* () {
      const { root, child, run } = yield* setup
      const db = (yield* Database.Service).db
      const caller = yield* root()
      const subagent = yield* child(caller.id)
      const prompt = (to: Session.ID) =>
        run(caller.id, `tools.opencode.session.prompt({ sessionID: "${to}", text: "hi" })`)
      expect(JSON.parse(yield* prompt(caller.id))).toEqual({ delivered: true })
      expect(yield* SessionInbox.list(db, caller.id)).toMatchObject([
        { payload: { metadata: { [CrossSessionTools.originKey]: { sessionID: caller.id } } } },
      ])
      expect(JSON.parse(yield* prompt(subagent.id))).toEqual({ delivered: true })
    }),
  )

  it.effect("prompt from a subagent reaches its parent and another top-level session", () =>
    Effect.gen(function* () {
      const { root, child, run } = yield* setup
      const parent = yield* root()
      const other = yield* root()
      const subagent = yield* child(parent.id)
      const prompt = (to: Session.ID) =>
        run(subagent.id, `tools.opencode.session.prompt({ sessionID: "${to}", text: "hi" })`)
      // An automation's subagent run reports to no one, so prompting its parent is how it sends results back.
      expect(JSON.parse(yield* prompt(parent.id))).toEqual({ delivered: true })
      expect(JSON.parse(yield* prompt(other.id))).toEqual({ delivered: true })
    }),
  )

  it.effect("refuses a subagent caller at the subagent depth limit", () =>
    Effect.gen(function* () {
      const { root, child, run } = yield* setup
      const config = yield* Config.Test
      const parent = yield* root()
      const subagent = yield* child(parent.id)
      const create = (id: Session.ID) => run(id, `tools.opencode.session.create({})`)
      const nested = JSON.parse(yield* create(subagent.id))
      expect(nested.directory).toBe(subagent.location.directory)
      expect(yield* create(nested.sessionID)).toContain(
        "Subagent depth limit reached (2), so this session can't reach other sessions.",
      )
      const independent = JSON.parse(yield* create(parent.id))
      const grandchild = yield* child(independent.sessionID)
      expect(yield* create(grandchild.id)).toContain("Subagent depth limit reached (2)")
      yield* config.setEntries([
        new Document({
          type: "document",
          info: new Info({ experimental: new ConfigExperimental.Info({ subagent_depth: 1 }) }),
        }),
      ])
      expect(yield* create(subagent.id)).toContain(
        "Subagent depth limit reached (1), so this session can't reach other sessions.",
      )
    }),
  )

  it.effect("puts the origin notice before a prompt from another session", () =>
    Effect.gen(function* () {
      const { root } = yield* setup
      const hooks = yield* PluginHooks.Service
      const caller = yield* root()
      const event = {
        sessionID: caller.id,
        agent: Agent.defaultID,
        model: Model.Ref.make({ providerID: Provider.ID.make("test"), id: Model.ID.make("test") }),
        system: [],
        messages: [
          {
            ...Message.user("hi"),
            metadata: { [CrossSessionTools.originKey]: { sessionID: Session.ID.make("ses_sender") } },
          },
        ],
        tools: {},
        options: {},
      }
      yield* hooks.trigger("session", "context", event)
      expect(event.messages.map((message) => message.content)).toMatchObject([
        [{ type: "text", text: "[From session ses_sender — respond normally here, do not reply back unless asked]" }],
        [{ type: "text", text: "hi" }],
      ])
    }),
  )
})
