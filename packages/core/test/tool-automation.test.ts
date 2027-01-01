import { describe, expect, spyOn } from "bun:test"
import { DateTime, Effect, Layer, Stream } from "effect"
import { Agent } from "@opencode/core/agent"
import { Automation } from "@opencode/core/automation"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Config } from "@opencode/core/config"
import { Environment } from "@opencode/core/environment/index"
import { PermissionPolicy } from "@opencode/core/permission/policy"
import { Project } from "@opencode/core/project"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { Tool } from "@opencode/core/tool"
import { AutomationTools } from "@opencode/core/tool/plugin/automation"
import { Workspace } from "@opencode/core/workspace"
import { Document, Info } from "@opencode/schema/config"
import type { CommandDefinition } from "@opencode/plugin/effect/command"
import { testEffect } from "./lib/effect"
import { permissionLayer } from "./lib/permission"
import { codeModeListings, executeTool, registerToolPlugin, toolIdentity, toolNodeReplacements } from "./lib/tool"

const sessionID = Session.ID.make("ses_automation_tool_test")
const otherSessionID = Session.ID.make("ses_automation_tool_other")
const projects: Record<string, Project.ID> = {
  [sessionID]: Project.ID.make("prj_one"),
  [otherSessionID]: Project.ID.make("prj_two"),
}
const now = DateTime.makeUnsafe("2026-10-27T13:00:00Z")
const names = [
  "automation_create",
  "automation_update",
  "automation_list",
  "automation_pause",
  "automation_resume",
  "automation_delete",
].map((name) => name.replace("automation_", "automation."))

const it = testEffect(AppNodeBuilder.build(Tool.node, toolNodeReplacements()))
/** The server's own environment, which the tool layer does not build on its own. */
const localEnvironment = Layer.succeed(
  Environment.Service,
  Environment.make(Environment.localID, Environment.makeMemoryDriver(), { local: true }),
)

/** An in-memory Automation service. The real one is covered in automation.test.ts; this exercises the tool layer. */
const memory = () => {
  const rows = new Map<Automation.ID, Automation.Info>()
  const config = { enabled: true }
  const find = (id: Automation.ID): Effect.Effect<Automation.Info, Automation.NotFoundError> => {
    const info = rows.get(id)
    return info ? Effect.succeed(info) : Effect.fail(new Automation.NotFoundError({ automationID: id }))
  }
  const schedule = (trigger: Automation.Trigger, status: "active" | "paused" = "active"): Automation.Schedule =>
    trigger.type === "event"
      ? { type: "watch", trigger, state: { type: status } }
      : { type: "timer", trigger, state: { type: status, nextDue: DateTime.add(now, { minutes: 20 }) } }
  const mergeAction = (base: Automation.Action, patch: Automation.ActionUpdate | undefined): Automation.Action => {
    if (patch === undefined) return base
    if (base.type === "prompt" && patch.type === "prompt")
      return { type: "prompt", prompt: patch.prompt ?? base.prompt, to: patch.to ?? base.to }
    if (base.type === "code" && patch.type === "code") {
      const args = patch.args === undefined ? base.args : (patch.args ?? undefined)
      const timeout = patch.timeout === undefined ? base.timeout : (patch.timeout ?? undefined)
      return {
        type: "code",
        code: patch.code ?? base.code,
        ...(args !== undefined && { args }),
        state: patch.state === undefined ? base.state : patch.state,
        ...(timeout !== undefined && { timeout }),
      }
    }
    if (base.type === "shell" && patch.type === "shell") {
      const timeout = patch.timeout === undefined ? base.timeout : (patch.timeout ?? undefined)
      return { type: "shell", command: patch.command ?? base.command, ...(timeout !== undefined && { timeout }) }
    }
    return base
  }
  const setStatus = (id: Automation.ID, status: "active" | "paused") =>
    find(id).pipe(
      Effect.map((info) => {
        const next: Automation.Info = { ...info, schedule: schedule(info.schedule.trigger, status) }
        rows.set(id, next)
        return next
      }),
    )
  const service = Automation.Service.of({
    create: (input) =>
      Effect.sync(() => {
        const action: Automation.Action =
          input.action.type === "prompt"
            ? { ...input.action, to: input.action.to ?? { type: "session", sessionID: input.sessionID! } }
            : input.action.type === "code"
              ? { ...input.action, state: input.action.state ?? null }
              : input.action
        const info: Automation.Info = {
          id: Automation.ID.make(`aut_${rows.size + 1}`),
          name: input.name,
          projectID: projects[input.sessionID!]!,
          sessionID: input.sessionID,
          directory: AbsolutePath.make("/project"),
          schedule: schedule(input.trigger),
          action,
          running: false,
          runCount: 0,
          time: { created: now, updated: now, ...(input.expires !== undefined && { expires: input.expires }) },
        }
        rows.set(info.id, info)
        return info
      }),
    list: (input) =>
      Effect.sync(() => ({
        data: [...rows.values()].filter((info) => info.projectID === input?.projectID),
        cursor: {},
      })),
    get: (id, options) =>
      find(id).pipe(
        Effect.filterOrFail(
          (info) => options?.projectID === undefined || info.projectID === options.projectID,
          () => new Automation.NotFoundError({ automationID: id }),
        ),
      ),
    update: (id, changes) =>
      find(id).pipe(
        Effect.map((info) => {
          const expires = changes.expires === undefined ? info.time.expires : (changes.expires ?? undefined)
          const status = info.schedule.state.type === "paused" ? "paused" : "active"
          const next: Automation.Info = {
            ...info,
            name: changes.name ?? info.name,
            schedule: changes.trigger ? schedule(changes.trigger, status) : info.schedule,
            action: changes.replaceAction
              ? changes.replaceAction.type === "prompt"
                ? { ...changes.replaceAction, to: changes.replaceAction.to ?? { type: "session", sessionID: info.sessionID! } }
                : changes.replaceAction.type === "code"
                  ? { ...changes.replaceAction, state: changes.replaceAction.state ?? null }
                  : changes.replaceAction
              : mergeAction(info.action, changes.action),
            time: {
              created: info.time.created,
              updated: now,
              ...(expires !== undefined && { expires }),
              ...(info.time.lastRun !== undefined && { lastRun: info.time.lastRun }),
            },
          }
          rows.set(id, next)
          return next
        }),
      ),
    pause: (id) => setStatus(id, "paused"),
    resume: (id) => setStatus(id, "active"),
    runNow: find,
    remove: (id) => find(id).pipe(Effect.map(() => void rows.delete(id))),
    zones: () => Effect.succeed(new Map()),
    enabled: () => Effect.sync(() => config.enabled),
    tick: Effect.void,
    run: Effect.never,
  })
  return { rows, config, service }
}

const sessions = Layer.succeed(Session.Service, {
  get: (id: Session.ID) =>
    Effect.succeed({ id, projectID: projects[id]!, location: { directory: AbsolutePath.make("/project") } }),
} as unknown as Session.Interface)

const setup = (automationsEnabled?: boolean) =>
  Effect.gen(function* () {
    const automations = memory()
    const commands: CommandDefinition[] = []
    const prompts: unknown[] = []
    yield* registerToolPlugin(AutomationTools.Plugin, {
      event: { subscribe: () => Stream.never },
      command: {
        list: () => Effect.die("unused command.list"),
        reload: () => Effect.void,
        transform: (callback) =>
          Effect.sync(() => {
            callback({ add: (definition) => commands.push(definition) })
            return { dispose: Effect.void }
          }),
      },
      session: { prompt: (input) => Effect.sync(() => prompts.push(input)).pipe(Effect.as(undefined as never)) },
    }).pipe(
      Effect.provide(
        Config.testLayer([
          new Document({
            type: "document",
            info: new Info({ automations: automationsEnabled, timezone: "America/New_York" }),
          }),
        ]),
      ),
      Effect.provide(Layer.succeed(Automation.Service, automations.service)),
      Effect.provide(sessions),
      Effect.provide(permissionLayer({ assert: () => Effect.void })),
      Effect.provide(localEnvironment),
    )
    return { registry: yield* Tool.Service, ...automations, commands, prompts }
  })

/** Runs one Code Mode call, the way the model reaches these tools. */
const call = (registry: Tool.Interface, name: string, input: unknown, session = sessionID) =>
  executeTool(registry, {
    sessionID: session,
    ...toolIdentity,
    call: {
      type: "tool-call",
      id: `call-${name}`,
      name: "execute",
      input: { code: `return await tools.${name.replace("automation_", "automation.")}(${JSON.stringify(input)})` },
    },
  })
const run = (registry: Tool.Interface, name: string, input: unknown, session = sessionID) =>
  call(registry, name, input, session).pipe(
    Effect.map((result) => JSON.parse(result.content?.[0]?.type === "text" ? result.content[0].text : "")),
  )

/** Calls a tool directly, as a model does when Code Mode is denied, and returns the text it reads. */
const direct = (registry: Tool.Interface, name: string, input: unknown) =>
  registry.snapshot(PermissionPolicy.fromRules([{ action: "execute", resource: "*", effect: "deny" }])).pipe(
    Effect.flatMap((tools) =>
      tools.execute({
        sessionID,
        ...toolIdentity,
        call: { type: "tool-call", id: `call-direct-${name}`, name, input },
      }),
    ),
    Effect.map((result) => result.content?.map((part) => (part.type === "text" ? part.text : "")).join("")),
    Effect.orDie,
  )

const paths = (registry: Tool.Interface) =>
  registry
    .snapshot()
    .pipe(
      Effect.map((snapshot) =>
        snapshot.codeModeCatalog ? codeModeListings(snapshot.codeModeCatalog).map((tool) => tool.path) : [],
      ),
    )

describe("AutomationTools", () => {
  it.effect("are available by default and absent when automations is false", () =>
    Effect.gen(function* () {
      const off = yield* setup(false)
      expect(yield* paths(off.registry)).not.toContain(names[0])
      expect(off.commands).toEqual([])
      const enabled = yield* setup()
      expect(yield* paths(enabled.registry)).toEqual(expect.arrayContaining(names))
      expect(enabled.commands.map((command) => command.name)).toEqual(["automation"])
      // Field descriptions on optional inputs reach the signature the model reads.
      const create = codeModeListings((yield* enabled.registry.snapshot()).codeModeCatalog!).find(
        (tool) => tool.path === "automation.create",
      )?.line
      for (const description of [
        "When it runs:",
        "When it stops for good:",
        "Max run duration for code and shell only",
        "IANA time zone.",
        "Where the prompt goes:",
        "JSON passed to every run as input.args.",
      ])
        expect(create).toContain(description)
      expect(create).toContain("timeout?: string,")
    }),
  )

  it.effect("passes the originating tool call to the service when creating an event watch", () =>
    Effect.gen(function* () {
      const { registry, service } = yield* setup()
      const create = spyOn(service, "create")
      const request = {
        name: "watch build",
        trigger: { type: "event", server: "ci", event: "build.changed" },
        action: { type: "prompt", prompt: "Check the build" },
      }
      yield* run(registry, "automation_create", request)
      expect(create).toHaveBeenCalledWith(
        { ...request, sessionID },
        {
          sessionID,
          agent: toolIdentity.agent,
          source: { type: "tool", messageID: toolIdentity.messageID, id: expect.any(String) },
        },
      )
    }),
  )

  it.effect("creates, lists, pauses, resumes and deletes this project's automations", () =>
    Effect.gen(function* () {
      const { registry, rows, service } = yield* setup()

      expect(
        yield* run(registry, "automation_create", {
          name: "build",
          trigger: { type: "at", at: "in 20 minutes" },
          action: { type: "prompt", prompt: "check the build" },
        }),
      ).toMatchObject({
        id: "aut_1",
        name: "build",
        sessionID,
        trigger: { type: "at", at: "1970-01-01T00:20:00.000Z" },
        action: { type: "prompt", prompt: "check the build", to: { session: sessionID } },
        status: "active",
        nextDueAt: "2026-10-27T09:20:00.000-04:00",
      })
      expect([...rows.values()][0]).toMatchObject({ sessionID })

      expect(yield* run(registry, "automation_list", {})).toMatchObject({
        automations: [{ id: "aut_1", status: "active", sessionID }],
      })
      const update = spyOn(service, "update")
      expect(
        yield* run(registry, "automation_update", {
          id: "aut_1",
          trigger: { type: "every", every: "2 hours" },
          expires: false,
        }),
      ).toMatchObject({ id: "aut_1", name: "build", trigger: { type: "every", every: "2 hours" } })
      expect(update).toHaveBeenCalledWith(
        "aut_1",
        { name: undefined, trigger: { type: "every", every: 7_200_000 }, tz: null, expires: null },
        expect.objectContaining({ sessionID, agent: toolIdentity.agent }),
      )
      yield* run(registry, "automation_create", {
        name: "counter",
        trigger: { type: "every", every: "1 hour" },
        action: { type: "code", code: "return { state: (state ?? 0) + 1 }" },
      })
      expect(yield* run(registry, "automation_update", { id: "aut_2", state: 3 })).toMatchObject({
        id: "aut_2",
        state: 3,
      })
      expect(update).toHaveBeenCalledWith(
        "aut_2",
        {
          name: undefined,
          trigger: undefined,
          tz: undefined,
          expires: undefined,
          action: { type: "code", timeout: undefined, state: 3 },
        },
        expect.objectContaining({ sessionID, agent: toolIdentity.agent }),
      )
      expect(yield* run(registry, "automation_pause", { id: "aut_1" })).toMatchObject({ status: "paused" })
      expect(yield* run(registry, "automation_resume", { id: "aut_1" })).toMatchObject({ status: "active" })
      expect(yield* run(registry, "automation_delete", { id: "aut_1" })).toEqual({ id: "aut_1", removed: true })
      expect(yield* run(registry, "automation_delete", { id: "aut_2" })).toEqual({ id: "aut_2", removed: true })
      expect(rows.size).toBe(0)
    }),
  )

  it.effect("/automation hands the request to the model with the automation instructions", () =>
    Effect.gen(function* () {
      const { commands, prompts } = yield* setup()
      yield* commands[0]!
        .execute({ sessionID, prompt: { text: "  every morning at 9 check CI  " }, delivery: "steer" })
        .pipe(Effect.orDie)
      expect(prompts).toHaveLength(1)
      expect(prompts[0]).toMatchObject({ sessionID, delivery: "steer" })
      const text = (prompts[0] as { text: string }).text
      expect(text).toContain("every morning at 9 check CI")
      expect(text).not.toContain("$ARGUMENTS")
    }),
  )

  it.effect("rechecks config on each call, since a request keeps its tools after config reloads", () =>
    Effect.gen(function* () {
      const { registry, rows, config } = yield* setup()
      yield* run(registry, "automation_create", {
        name: "ping",
        trigger: { type: "every", every: "1 hour" },
        action: { type: "prompt", prompt: "ping" },
      })
      config.enabled = false

      // automation_create checks config inside the service, which this in-memory one skips.
      for (const [name, input] of [
        ["automation_list", {}],
        ["automation_update", { id: "aut_1", name: "pong" }],
        ["automation_pause", { id: "aut_1" }],
        ["automation_resume", { id: "aut_1" }],
        ["automation_delete", { id: "aut_1" }],
      ] as const) {
        expect(yield* call(registry, name, input)).toMatchObject({
          content: [{ type: "text", text: expect.stringContaining("Automations are disabled") }],
          metadata: { error: true },
        })
      }
      expect(rows.get(Automation.ID.make("aut_1"))).toMatchObject({ schedule: { state: { type: "active" } }, name: "ping" })
    }),
  )

  it.effect("rejects a malformed trigger, target or empty name", () =>
    Effect.gen(function* () {
      const { registry, rows } = yield* setup()
      const bad = (input: unknown) => call(registry, "automation_create", input)
      expect(
        yield* bad({ name: "x", trigger: { every: "1 hour" }, action: { type: "prompt", prompt: "ping" } }),
      ).toMatchObject({ metadata: { error: true } })
      expect(
        yield* bad({
          name: "x",
          trigger: { type: "every", every: "1 hour" },
          action: {
            type: "prompt",
            prompt: "ping",
            to: { session: otherSessionID, subagent: Agent.ID.make("general") },
          },
        }),
      ).toMatchObject({ metadata: { error: true } })
      expect(
        yield* bad({
          name: "",
          trigger: { type: "every", every: "1 hour" },
          action: { type: "prompt", prompt: "ping" },
        }),
      ).toMatchObject({ metadata: { error: true } })
      expect(rows.size).toBe(0)
      yield* run(registry, "automation_create", {
        name: "x",
        trigger: { type: "every", every: "1 hour" },
        action: { type: "prompt", prompt: "ping" },
      })
      for (const input of [
        { id: "aut_1", name: "" },
        { id: "aut_1", trigger: { every: "1 hour" } },
        { id: "aut_1", timeout: true },
        { name: "y" },
      ])
        expect(yield* call(registry, "automation_update", input)).toMatchObject({ metadata: { error: true } })
      expect(rows.get(Automation.ID.make("aut_1"))).toMatchObject({ name: "x" })
      // Unknown keys are dropped, so an update with nothing else must fail rather than report a no-op as a success.
      expect(yield* call(registry, "automation_update", { id: "aut_1", prompt: "pong" })).toMatchObject({
        content: [{ type: "text", text: expect.stringContaining("No changes given") }],
        metadata: { error: true },
      })
      expect(yield* run(registry, "automation_update", { id: "aut_1", state: null })).toMatchObject({ id: "aut_1" })
      expect(
        yield* run(registry, "automation_update", { id: "aut_1", action: { type: "prompt", prompt: "pong" } }),
      ).toMatchObject({ action: { type: "prompt", prompt: "pong" } })
    }),
  )

  it.effect("puts each automation's id, trigger, status, next run, action and creator in text", () =>
    Effect.gen(function* () {
      const { registry } = yield* setup()
      expect(
        yield* direct(registry, "automation_create", {
          name: "ci",
          trigger: { type: "every", every: "1 hour" },
          action: { type: "prompt", prompt: "check CI" },
        }),
      ).toBe(
        `Created: aut_1 "ci": every 1 hour (America/New_York), active, next 2026-10-27T09:20:00.000-04:00, prompt ${sessionID}: "check CI", created by ${sessionID}`,
      )
      yield* direct(registry, "automation_create", {
        name: "watch",
        trigger: { type: "cron", cron: "0 9 * * 1-5" },
        action: { type: "code", code: `\n  const t = await tools.slack.read_thread({})\n  return { state: t }` },
      })
      yield* direct(registry, "automation_pause", { id: "aut_2" })
      const list = yield* direct(registry, "automation_list", {})
      expect(list?.split("\n").slice(1)).toEqual([
        `aut_1 "ci": every 1 hour (America/New_York), active, next 2026-10-27T09:20:00.000-04:00, prompt ${sessionID}: "check CI", created by ${sessionID}`,
        `aut_2 "watch": cron "0 9 * * 1-5" (America/New_York), paused, next 2026-10-27T09:20:00.000-04:00, code: "const t = await tools.slack.read_thread({})", created by ${sessionID}`,
      ])
      expect(list).toStartWith("Now: ")
      expect(yield* run(registry, "automation_list", {})).toMatchObject({
        automations: [
          { id: "aut_1", sessionID },
          { id: "aut_2", action: { type: "code" }, sessionID },
        ],
      })
    }),
  )

  it.effect("formats every trigger and action variant in text summaries", () =>
    Effect.gen(function* () {
      const { registry } = yield* setup()
      const cases = [
        {
          trigger: { type: "at", at: "2026-10-27T14:00:00Z" },
          action: { type: "shell", command: "echo once" },
          triggerText: "at 2026-10-27T14:00:00.000Z",
          actionText: `shell: "echo once"`,
        },
        {
          trigger: { type: "every", every: "1 hour" },
          action: { type: "prompt", prompt: "ping" },
          triggerText: "every 1 hour",
          actionText: `prompt ${sessionID}: "ping"`,
        },
        {
          trigger: { type: "cron", cron: "0 9 * * 1-5" },
          action: { type: "code", code: "await tools.slack.read_thread({})" },
          triggerText: `cron "0 9 * * 1-5"`,
          actionText: `code: "await tools.slack.read_thread({})"`,
        },
        {
          trigger: { type: "event", server: "ci", event: "build.changed" },
          action: { type: "prompt", prompt: "check", to: { subagent: "helper" } },
          triggerText: "on ci build.changed",
          actionText: `prompt subagent helper: "check"`,
        },
        {
          trigger: { type: "every", every: "1 hour" },
          action: { type: "prompt", prompt: "check", to: { subagent: "helper", model: "test/subagent#low" } },
          triggerText: "every 1 hour",
          actionText: `prompt subagent helper on test/subagent#low: "check"`,
        },
      ] as const
      for (const item of cases) {
        const text = yield* direct(registry, "automation_create", {
          name: "summary",
          trigger: item.trigger,
          action: item.action,
        })
        expect(text).toContain(`: ${item.triggerText} (`)
        expect(text).toContain(`, ${item.actionText}`)
      }
    }),
  )

  it.effect("registers nothing in a confined workspace environment", () =>
    Effect.gen(function* () {
      const commands: CommandDefinition[] = []
      yield* registerToolPlugin(AutomationTools.Plugin, {
        event: { subscribe: () => Stream.never },
        command: {
          list: () => Effect.die("unused command.list"),
          reload: () => Effect.void,
          transform: (callback) =>
            Effect.sync(() => {
              callback({ add: (definition) => commands.push(definition) })
              return { dispose: Effect.void }
            }),
        },
      }).pipe(
        Effect.provide(Config.testLayer()),
        Effect.provide(Layer.succeed(Automation.Service, memory().service)),
        Effect.provide(sessions),
        Effect.provide(
          Layer.succeed(
            Environment.Service,
            Environment.workspace(Workspace.ID.make("wrk_automation_tool"), Environment.makeMemoryDriver()),
          ),
        ),
      )
      expect(yield* paths(yield* Tool.Service)).toEqual([])
      expect(commands).toEqual([])
    }),
  )

  it.effect("keeps automation tools registered on a bare server environment", () =>
    Effect.gen(function* () {
      const commands: CommandDefinition[] = []
      yield* registerToolPlugin(AutomationTools.Plugin, {
        event: { subscribe: () => Stream.never },
        command: {
          list: () => Effect.die("unused command.list"),
          reload: () => Effect.void,
          transform: (callback) =>
            Effect.sync(() => {
              callback({ add: (definition) => commands.push(definition) })
              return { dispose: Effect.void }
            }),
        },
      }).pipe(
        Effect.provide(Config.testLayer()),
        Effect.provide(Layer.succeed(Automation.Service, memory().service)),
        Effect.provide(sessions),
        Effect.provide(Layer.succeed(Environment.Service, Environment.bare())),
      )
      expect(yield* paths(yield* Tool.Service)).toContain("automation.create")
      expect(commands.map((command) => command.name)).toContain("automation")
    }),
  )

  it.effect("treats another project's automation as missing", () =>
    Effect.gen(function* () {
      const { registry, rows } = yield* setup()
      yield* run(
        registry,
        "automation_create",
        { name: "ping", trigger: { type: "every", every: "1 hour" }, action: { type: "prompt", prompt: "ping" } },
        otherSessionID,
      )

      expect(yield* run(registry, "automation_list", {})).toMatchObject({ automations: [] })
      for (const name of ["automation_update", "automation_pause", "automation_resume", "automation_delete"]) {
        expect(yield* call(registry, name, { id: "aut_1" })).toMatchObject({
          content: [{ type: "text", text: expect.stringContaining("Automation not found: aut_1") }],
          metadata: { error: true },
        })
      }
      expect(rows.get(Automation.ID.make("aut_1"))).toMatchObject({ schedule: { state: { type: "active" } }, sessionID: otherSessionID })
    }),
  )
})
