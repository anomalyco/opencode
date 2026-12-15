import { describe, expect } from "bun:test"
import { Message } from "@opencode/ai/effect"
import { Agent } from "@opencode/core/agent"
import { Config } from "@opencode/core/config"
import { Database } from "@opencode/core/database/database"
import { Flag } from "@opencode/core/flag"
import { Location } from "@opencode/core/location"
import { Permission } from "@opencode/core/permission"
import { Plugin } from "@opencode/core/plugin"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { PluginHost } from "@opencode/core/plugin/host"
import { Provider } from "@opencode/core/provider"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionInbox } from "@opencode/core/session/inbox"
import { Tool } from "@opencode/core/tool"
import { CrossSessionTools } from "@opencode/core/tool/plugin/cross-session"
import { Document, Info } from "@opencode/schema/config"
import { ConfigExperimental } from "@opencode/schema/config/experimental"
import { Model } from "@opencode/schema/model"
import { Effect, Layer } from "effect"
import fs from "fs"
import os from "os"
import path from "path"
import { testEffect } from "./lib/effect"
import { executeTool, toolIdentity } from "./lib/tool"
import { makePluginTestLayer } from "./plugin/fixture"

// Prompts need the session's directory to exist.
const ref = Location.Ref.make({
  directory: AbsolutePath.make(fs.mkdtempSync(path.join(os.tmpdir(), "cross-session-"))),
})

const it = testEffect(
  makePluginTestLayer(undefined, undefined, [SessionExecution.node.replace(SessionExecution.noopLayer)]).pipe(
    Layer.provide(Layer.succeed(Flag.Overrides, "session_tools")),
  ),
)

const setup = Effect.gen(function* () {
  const agents = yield* Agent.Service
  const sessions = yield* Session.Service
  const registry = yield* Tool.Service
  yield* CrossSessionTools.Plugin.effect(yield* PluginHost.make(yield* Plugin.Service, "test"))
  yield* agents.transform((editor) => editor.update(Agent.defaultID, (agent) => void (agent.mode = "primary")))
  const root = (input?: { agent?: Agent.ID; permissions?: Permission.Ruleset }) =>
    sessions.create({ location: ref, ...input })
  const child = (parentID: Session.ID) => sessions.create({ parentID })
  // Runs a Code Mode call from `sessionID` and returns its result, or the error message it threw.
  const run = (sessionID: Session.ID, code: string, agent = toolIdentity.agent) =>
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
  return { root, child, run, sessions }
})

describe("cross-session tools", () => {
  it.effect("create delivers its prompt with the calling session as the origin", () =>
    Effect.gen(function* () {
      const { root, run } = yield* setup
      const db = (yield* Database.Service).db
      const caller = yield* root()
      const created = JSON.parse(yield* run(caller.id, `tools.opencode.session.create({ prompt: "hi" })`))
      expect(created.directory).toBe(ref.directory)
      expect(yield* SessionInbox.list(db, created.sessionID)).toMatchObject([
        { payload: { metadata: { [CrossSessionTools.originKey]: { sessionID: caller.id } } } },
      ])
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

  it.effect("prompt delivers to the caller itself but refuses a subagent", () =>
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
      expect(yield* prompt(subagent.id)).toContain(`Session ${subagent.id} is a subagent.`)
    }),
  )

  it.effect("prompt refuses a subagent's parent but reaches another top-level session", () =>
    Effect.gen(function* () {
      const { root, child, run } = yield* setup
      const parent = yield* root()
      const other = yield* root()
      const subagent = yield* child(parent.id)
      const prompt = (to: Session.ID) =>
        run(subagent.id, `tools.opencode.session.prompt({ sessionID: "${to}", text: "hi" })`)
      expect(yield* prompt(parent.id)).toContain(
        `Session ${parent.id} started this subagent. Put the result in your final response instead.`,
      )
      expect(JSON.parse(yield* prompt(other.id))).toEqual({ delivered: true })
    }),
  )

  it.effect("refuses a subagent caller at the subagent depth limit", () =>
    Effect.gen(function* () {
      const { root, child, run } = yield* setup
      const config = yield* Config.Test
      const subagent = yield* child((yield* root()).id)
      const nested = yield* child(subagent.id)
      const create = (id: Session.ID) => run(id, `tools.opencode.session.create({})`)
      expect(JSON.parse(yield* create(subagent.id))).toMatchObject({ directory: ref.directory })
      expect(yield* create(nested.id)).toContain(
        "Subagent depth limit reached (2), so this session can't reach other sessions.",
      )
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

  it.effect("refuses session creation only when the whole subagent action is denied", () =>
    Effect.gen(function* () {
      const { root, run } = yield* setup
      const agents = yield* Agent.Service
      yield* agents.transform((editor) => {
        editor.update(Agent.ID.make("lead"), (agent) => {
          agent.mode = "primary"
          agent.permissions = [
            { action: "*", resource: "*", effect: "allow" },
            { action: "subagent", resource: "*", effect: "deny" },
          ]
        })
        editor.update(Agent.ID.make("narrow"), (agent) => {
          agent.mode = "primary"
          agent.permissions = [
            { action: "*", resource: "*", effect: "allow" },
            { action: "subagent", resource: "*", effect: "deny" },
            { action: "subagent", resource: "reviewer", effect: "allow" },
          ]
        })
      })

      // An agent rule that denies the whole action blocks creating a root session, but not explicit prompts.
      const caller = yield* root({ agent: Agent.ID.make("lead") })
      const target = yield* root()
      expect(yield* run(caller.id, "tools.opencode.session.create({})", Agent.ID.make("lead"))).toContain(
        "can't start subagents, so it can't create another session",
      )
      expect(
        JSON.parse(
          yield* run(
            caller.id,
            `tools.opencode.session.prompt({ sessionID: "${target.id}", text: "hi" })`,
            Agent.ID.make("lead"),
          ),
        ),
      ).toEqual({ delivered: true })

      // Session rules work the same way, and one still-allowed target keeps creation available.
      const denied = yield* root({ permissions: [{ action: "subagent", resource: "*", effect: "deny" }] })
      expect(yield* run(denied.id, "tools.opencode.session.create({})")).toContain(
        "can't start subagents, so it can't create another session",
      )
      const narrow = yield* root({ agent: Agent.ID.make("narrow") })
      expect(
        JSON.parse(yield* run(narrow.id, "tools.opencode.session.create({})", Agent.ID.make("narrow"))),
      ).toMatchObject({ directory: ref.directory })
    }),
  )

  it.effect("fails closed when the executing agent is unresolved", () =>
    Effect.gen(function* () {
      const { root, run } = yield* setup
      const agent = Agent.ID.make("missing")
      const caller = yield* root({ agent })
      expect(yield* run(caller.id, "tools.opencode.session.create({})", agent)).toContain(
        "can't start subagents, so it can't create another session",
      )
    }),
  )

  it.effect("checks the executing agent rather than a session agent switched mid-run", () =>
    Effect.gen(function* () {
      const { root, run, sessions } = yield* setup
      const agents = yield* Agent.Service
      yield* agents.transform((editor) =>
        editor.update(Agent.ID.make("lead"), (agent) => {
          agent.mode = "primary"
          agent.permissions = [
            { action: "*", resource: "*", effect: "allow" },
            { action: "subagent", resource: "*", effect: "deny" },
          ]
        }),
      )
      const caller = yield* root({ agent: Agent.ID.make("lead") })
      yield* sessions.switchAgent({ sessionID: caller.id, agent: Agent.defaultID })
      expect(yield* run(caller.id, "tools.opencode.session.create({})", Agent.ID.make("lead"))).toContain(
        "can't start subagents, so it can't create another session",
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
