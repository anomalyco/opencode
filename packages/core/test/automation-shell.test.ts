import { expect } from "bun:test"
import { Agent } from "@opencode/core/agent"
import { Automation } from "@opencode/core/automation"
import { AutomationTable } from "@opencode/core/automation/sql"
import { Bus } from "@opencode/core/bus"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Flag } from "@opencode/core/flag"
import { Instance } from "@opencode/core/instance/service"
import { Permission } from "@opencode/core/permission"
import { PersistentPty } from "@opencode/core/persistent-pty"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { Session } from "@opencode/core/session"
import { SessionEvent } from "@opencode/core/session/event"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionInboxTable } from "@opencode/core/session/sql"
import { AbsolutePath } from "@opencode/schema/schema"
import { Tool } from "@opencode/schema/tool"
import { Workspace } from "@opencode/core/workspace"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { eq } from "drizzle-orm"
import { Clock, Effect, Fiber, Layer, Schedule } from "effect"
import { rm } from "node:fs/promises"
import path from "node:path"
import { offlineModels } from "./fixture/models"
import { disabledPersistentPtyLayer } from "./fixture/persistent-pty"
import { tmpdirScoped } from "./fixture/tmpdir"
import { testEffect } from "./lib/effect"

const appLayer = AppNodeBuilder.build(
  LayerNode.group([Automation.node, Bus.node, Database.node, Instance.node, Session.node]),
  [
    offlineModels,
    PersistentPty.node.replace(disabledPersistentPtyLayer),
    SessionExecution.node.replace(
      Layer.mock(SessionExecution.Service, { wake: () => Effect.die("Shell actions must not wake a session") }),
    ),
  ],
)
const it = testEffect(appLayer)
const noFullCodeModeIt = testEffect(appLayer.pipe(Layer.provide(Layer.succeed(Flag.Overrides, "-full_codemode"))))

const command = "echo automation-output; exit 7"
const trigger = { type: "every", every: 3_600_000 } as const

it.live("approves the fixed command once and records a failed exit without waking a session", () =>
  Effect.gen(function* () {
    const directory = AbsolutePath.make((yield* tmpdirScoped()).path)
    yield* Effect.promise(() =>
      Bun.write(path.join(directory, "opencode.json"), JSON.stringify({ permission: { shell: "ask" } })),
    )
    const sessions = yield* Session.Service
    const session = yield* sessions.create({ location: { directory } })
    const instances = yield* Instance.Service
    const automations = yield* Automation.Service
    const invocation = Permission.invocation({
      sessionID: session.id,
      agent: Agent.defaultID,
      messageID: SessionMessage.ID.make("msg_automation_shell"),
      id: Tool.CallID.make("automation_create"),
    })
    const create = yield* automations
      .create({ name: "shell test", sessionID: session.id, trigger, action: { type: "shell", command } }, invocation)
      .pipe(Effect.forkChild)

    yield* Effect.gen(function* () {
      const permission = yield* Permission.Service
      const asks = yield* permission
        .forSession(session.id)
        .pipe(
          Effect.repeat({ until: (asks) => asks.length > 0, schedule: Schedule.spaced("10 millis") }),
          Effect.timeout("10 seconds"),
        )
      expect(asks).toMatchObject([
        {
          action: "shell",
          // PowerShell treats `exit` as a language statement, not a separate permission resource.
          resources: expect.arrayContaining(["echo automation-output"]),
          metadata: { automation: "shell test", trigger: { type: "every", every: "1 hour" }, unattended: true, command },
          source: invocation.source,
        },
      ])
      expect(asks[0]?.save).toBeUndefined()
      for (const ask of asks) yield* permission.reply({ requestID: ask.id, reply: "once" })
    }).pipe(instances.provide(session))

    const created = yield* Fiber.join(create)
    const database = yield* Database.Service
    yield* database.db
      .update(AutomationTable)
      .set({ next_due_at: yield* Clock.currentTimeMillis })
      .where(eq(AutomationTable.id, created.id))
      .run()
    yield* automations.tick
    const ran = yield* automations
      .get(created.id)
      .pipe(
        Effect.repeat({
          until: (row) => row.last !== undefined && "output" in row.last && row.last.output !== undefined,
          schedule: Schedule.spaced("10 millis"),
        }),
        Effect.timeout("10 seconds"),
      )
    expect(ran).toMatchObject({
      schedule: { state: { type: "active" } },
      runCount: 1,
      last: {
        type: "failed",
        output: expect.stringMatching(/^Exit code: 7\s+automation-output/),
      },
    })
    expect(yield* database.db.select().from(SessionInboxTable).all()).toEqual([])
  }),
)

it.live("reports a manual shell run as running until its command exits", () =>
  Effect.gen(function* () {
    const directory = AbsolutePath.make((yield* tmpdirScoped()).path)
    const sessions = yield* Session.Service
    const session = yield* sessions.create({
      location: { directory },
      permissions: [{ action: "shell", resource: "*", effect: "allow" }],
    })
    const automations = yield* Automation.Service
    const created = yield* automations.create({
      name: "slow",
      sessionID: session.id,
      trigger,
      // `sleep 1` works in both POSIX shells and PowerShell.
      action: { type: "shell", command: "sleep 1; echo slow-done" },
    })
    expect(created.running).toBe(false)

    // runNow returns once the command launches, while it still runs.
    expect(yield* automations.runNow(created.id)).toMatchObject({ runCount: 1, running: true })
    expect((yield* automations.list()).data.find((row) => row.id === created.id)?.running).toBe(true)

    const finished = yield* automations
      .get(created.id)
      .pipe(
        Effect.repeat({ until: (row) => !row.running, schedule: Schedule.spaced("20 millis") }),
        Effect.timeout("10 seconds"),
      )
    expect(finished).toMatchObject({ last: { type: "fired", output: expect.stringContaining("slow-done") } })

    // A command past the automation's timeout is stopped and fails the run; the next run still goes ahead.
    const limited = yield* automations.create({
      name: "limited",
      sessionID: session.id,
      trigger,
      action: { type: "shell", command: "sleep 30; echo late", timeout: 1_000 },
    })
    expect(limited.action).toMatchObject({ type: "shell", timeout: 1_000 })
    yield* automations.runNow(limited.id)
    const stopped = yield* automations
      .get(limited.id)
      .pipe(
        Effect.repeat({ until: (row) => !row.running, schedule: Schedule.spaced("20 millis") }),
        Effect.timeout("10 seconds"),
      )
    expect(stopped).toMatchObject({
      schedule: { state: { type: "active" } },
      runCount: 1,
      last: {
        type: "failed",
        output: "Timed out after 1 second",
      },
    })
    expect(yield* automations.runNow(limited.id)).toMatchObject({ runCount: 2, running: true })
  }),
)

it.live("pauses a command whose session becomes confined to a workspace environment", () =>
  Effect.gen(function* () {
    const directory = AbsolutePath.make((yield* tmpdirScoped()).path)
    yield* Effect.promise(() => Bun.write(path.join(directory, "opencode.json"), JSON.stringify({ automations: true })))
    const sessions = yield* Session.Service
    const session = yield* sessions.create({
      location: { directory },
      permissions: [{ action: "shell", resource: "*", effect: "allow" }],
    })
    const automations = yield* Automation.Service
    const created = yield* automations.create({
      name: "confined",
      sessionID: session.id,
      trigger,
      action: { type: "shell", command: "echo should-not-run" },
    })

    // This fixture does not run the session inbox. Project the move directly.
    const bus = yield* Bus.Service
    yield* bus.publish(SessionEvent.Moved, {
      sessionID: session.id,
      location: { directory, workspaceID: Workspace.ID.make("wrk_automation_shell") },
      projectID: session.projectID,
    })

    const database = yield* Database.Service
    yield* database.db
      .update(AutomationTable)
      .set({ next_due_at: yield* Clock.currentTimeMillis })
      .where(eq(AutomationTable.id, created.id))
      .run()
    yield* automations.tick
    expect(yield* automations.get(created.id)).toMatchObject({
      schedule: { state: { type: "paused" } },
      runCount: 0,
      last: {
        type: "failed",
        output: "The session that authorized this command runs in a workspace environment",
      },
    })
  }),
)

it.live("uses the saved location after the creating session moves and pauses if that directory disappears", () =>
  Effect.gen(function* () {
    const directory = AbsolutePath.make((yield* tmpdirScoped()).path)
    const destination = AbsolutePath.make((yield* tmpdirScoped()).path)
    yield* Effect.promise(() => Bun.write(path.join(directory, "opencode.json"), JSON.stringify({ automations: true })))
    const sessions = yield* Session.Service
    const session = yield* sessions.create({
      location: { directory },
      permissions: [{ action: "shell", resource: "*", effect: "allow" }],
    })
    const automations = yield* Automation.Service
    const created = yield* automations.create({
      name: "saved location",
      sessionID: session.id,
      trigger,
      action: { type: "shell", command: "echo automation-output" },
    })
    const directories: string[] = []
    const instances = yield* Instance.Service
    yield* Effect.gen(function* () {
      const hooks = yield* PluginHooks.Service
      yield* hooks.register("shell", "create.before", (input) =>
        Effect.sync(() => {
          directories.push(input.cwd)
        }),
      )
    }).pipe(instances.provide(session))

    // This fixture does not run the session inbox. Project the move directly.
    const bus = yield* Bus.Service
    yield* bus.publish(SessionEvent.Moved, {
      sessionID: session.id,
      location: { directory: destination },
      projectID: session.projectID,
    })
    expect((yield* sessions.get(session.id)).location.directory).toBe(destination)

    const database = yield* Database.Service
    const tick = Effect.gen(function* () {
      yield* database.db
        .update(AutomationTable)
        .set({ next_due_at: yield* Clock.currentTimeMillis })
        .where(eq(AutomationTable.id, created.id))
        .run()
      yield* automations.tick
    })
    yield* tick
    const ran = yield* automations
      .get(created.id)
      .pipe(
        Effect.repeat({
          until: (row) => row.last !== undefined && "output" in row.last && row.last.output !== undefined,
          schedule: Schedule.spaced("10 millis"),
        }),
        Effect.timeout("10 seconds"),
      )
    expect(ran).toMatchObject({ last: { type: "fired", output: expect.stringContaining("automation-output") } })
    expect(directories).toEqual([directory])

    yield* Effect.promise(() => rm(directory, { recursive: true, force: true }))
    yield* tick
    expect(yield* automations.get(created.id)).toMatchObject({
      schedule: { state: { type: "paused" } },
      runCount: 1,
      last: {
        type: "failed",
        output: `Directory no longer exists: ${directory}`,
      },
    })
    expect(directories).toEqual([directory])
  }),
)

it.live("rejects a shell action that changes to a denied external directory", () =>
  Effect.gen(function* () {
    const directory = AbsolutePath.make((yield* tmpdirScoped()).path)
    yield* Effect.promise(() =>
      Bun.write(
        path.join(directory, "opencode.json"),
        JSON.stringify({
          permission: { shell: "allow", external_directory: "deny" },
        }),
      ),
    )
    const sessions = yield* Session.Service
    const session = yield* sessions.create({ location: { directory } })
    const automations = yield* Automation.Service
    const error = yield* automations
      .create(
        {
          name: "outside",
          sessionID: session.id,
          trigger,
          action: { type: "shell", command: "cd ..; echo outside" },
        },
        Permission.invocation({
          sessionID: session.id,
          agent: Agent.defaultID,
          messageID: SessionMessage.ID.make("msg_external_directory"),
          id: Tool.CallID.make("automation_create"),
        }),
      )
      .pipe(Effect.flip)
    expect(error).toMatchObject({
      _tag: "Permission.BlockedError",
      permission: "external_directory",
    })
    expect((yield* automations.list()).data).toEqual([])
  }),
)

it.live("scheduled code uses session capabilities after one-time approval", () =>
  Effect.gen(function* () {
    const server = yield* Effect.acquireRelease(
      Effect.sync(() => Bun.serve({ hostname: "127.0.0.1", port: 0, fetch: () => new Response("ready") })),
      (server) => Effect.promise(() => server.stop(true)),
    )
    const sessions = yield* Session.Service
    const automations = yield* Automation.Service
    const directory = AbsolutePath.make((yield* tmpdirScoped()).path)
    yield* Effect.promise(() =>
      Bun.write(
        path.join(directory, "opencode.json"),
        JSON.stringify({
          experimental: { full_codemode: true },
          permission: {
            execute: "allow",
            shell: "ask",
            webfetch: "ask",
            read: "ask",
            edit: "ask",
            external_directory: "ask",
            glob: "ask",
          },
        }),
      ),
    )
    yield* Effect.promise(() => Bun.write(path.join(directory, "fixture.txt"), "fixture contents"))
    const session = yield* sessions.create({ location: { directory } })
    const creating = yield* automations
      .create({
        name: "check capabilities",
        sessionID: session.id,
        trigger,
        action: {
          type: "code",
          args: server.url.href,
          code: `
              const file = Bun.file("fixture.txt")
              const files = await new Bun.Glob("*.txt").scan()
              await Bun.write("result.txt", await file.text())
              const shell = await tools.shell({ command: "echo automation-output", description: "Print a test line" })
              const text = await (await fetch(args)).text()
              return { state: { files, output: shell.output.trim(), exitCode: shell.exitCode, text }, done: true }
            `,
        },
      })
      .pipe(Effect.forkChild)
    const instances = yield* Instance.Service
    yield* Effect.gen(function* () {
      const permission = yield* Permission.Service
      for (const action of ["shell", "webfetch", "read", "external_directory", "edit"]) {
        const asks = yield* permission
          .forSession(session.id)
          .pipe(
            Effect.repeat({ until: (asks) => asks.length > 0, schedule: Schedule.spaced("10 millis") }),
            Effect.timeout("10 seconds"),
          )
        expect(asks).toMatchObject([
          { action, resources: expect.arrayContaining(["*"]), metadata: { unattended: true, tools: ["shell"] } },
        ])
        expect(asks[0]?.save).toBeUndefined()
        for (const ask of asks) yield* permission.reply({ requestID: ask.id, reply: "once" })
      }
    }).pipe(instances.provide(session))
    // An unexpected extra request would keep creation waiting for approval.
    const created = yield* Fiber.join(creating).pipe(Effect.timeout("10 seconds"))
    // Run now instead of waiting for the one-hour interval.
    const database = yield* Database.Service
    yield* database.db
      .update(AutomationTable)
      .set({ next_due_at: yield* Clock.currentTimeMillis })
      .where(eq(AutomationTable.id, created.id))
      .run()
    yield* automations.tick
    expect(yield* automations.get(created.id)).toMatchObject({
      schedule: { state: { type: "done", reason: "finished" } },
      last: { type: "fired" },
      action: {
        type: "code",
        state: { files: ["fixture.txt"], output: "automation-output", exitCode: 0, text: "ready" },
      },
    })
    expect(yield* Effect.promise(() => Bun.file(path.join(directory, "result.txt")).text())).toBe("fixture contents")
  }),
)

noFullCodeModeIt.live("scheduled code enables full Code Mode file helpers with -full_codemode", () =>
  Effect.gen(function* () {
    const sessions = yield* Session.Service
    const automations = yield* Automation.Service
    const instances = yield* Instance.Service
    const directory = AbsolutePath.make((yield* tmpdirScoped()).path)
    yield* Effect.promise(() =>
      Bun.write(
        path.join(directory, "opencode.json"),
        JSON.stringify({
          permission: {
            execute: "allow",
            read: "allow",
            external_directory: "allow",
          },
        }),
      ),
    )
    yield* Effect.promise(() => Bun.write(path.join(directory, "fixture.txt"), "fixture contents"))
    const session = yield* sessions.create({ location: { directory } })
    expect(yield* Flag.enabled("full_codemode").pipe(instances.provide(session))).toBe(false)
    const created = yield* automations.create({
      name: "check full codemode runtime",
      sessionID: session.id,
      trigger,
      action: {
        type: "code",
        code: `
          const fromBun = await Bun.file("fixture.txt").text()
          const fromFile = await file("fixture.txt").text()
          return { state: { fromBun, fromFile, hasAgent: typeof agent !== "undefined" }, done: true }
        `,
      },
    })
    const database = yield* Database.Service
    yield* database.db
      .update(AutomationTable)
      .set({ next_due_at: yield* Clock.currentTimeMillis })
      .where(eq(AutomationTable.id, created.id))
      .run()
    yield* automations.tick
    expect(yield* automations.get(created.id)).toMatchObject({
      schedule: { state: { type: "done", reason: "finished" } },
      last: { type: "fired" },
      action: {
        type: "code",
        state: { fromBun: "fixture contents", fromFile: "fixture contents", hasAgent: false },
      },
    })
  }),
)

it.live("scheduled code using file() prompts at creation and runs unattended after approval", () =>
  Effect.gen(function* () {
    const sessions = yield* Session.Service
    const automations = yield* Automation.Service
    const directory = AbsolutePath.make((yield* tmpdirScoped()).path)
    yield* Effect.promise(() =>
      Bun.write(
        path.join(directory, "opencode.json"),
        JSON.stringify({
          permission: {
            execute: "allow",
            read: "ask",
            edit: "ask",
            external_directory: "ask",
          },
        }),
      ),
    )
    yield* Effect.promise(() => Bun.write(path.join(directory, "fixture.txt"), "fixture contents"))
    const session = yield* sessions.create({ location: { directory } })
    const creating = yield* automations
      .create({
        name: "read with file global",
        sessionID: session.id,
        trigger,
        action: {
          type: "code",
          code: `return { state: { text: await file("fixture.txt").text() }, done: true }`,
        },
      })
      .pipe(Effect.forkChild)
    const instances = yield* Instance.Service
    yield* Effect.gen(function* () {
      const permission = yield* Permission.Service
      for (const action of ["read", "external_directory"]) {
        const asks = yield* permission
          .forSession(session.id)
          .pipe(
            Effect.repeat({ until: (asks) => asks.length > 0, schedule: Schedule.spaced("10 millis") }),
            Effect.timeout("10 seconds"),
          )
        expect(asks).toMatchObject([
          { action, resources: expect.arrayContaining(["*"]), metadata: { unattended: true, tools: [] } },
        ])
        expect(asks[0]?.save).toBeUndefined()
        for (const ask of asks) yield* permission.reply({ requestID: ask.id, reply: "once" })
      }
    }).pipe(instances.provide(session))
    const created = yield* Fiber.join(creating).pipe(Effect.timeout("10 seconds"))
    const database = yield* Database.Service
    yield* database.db
      .update(AutomationTable)
      .set({ next_due_at: yield* Clock.currentTimeMillis })
      .where(eq(AutomationTable.id, created.id))
      .run()
    yield* automations.tick
    expect(yield* automations.get(created.id)).toMatchObject({
      schedule: { state: { type: "done", reason: "finished" } },
      last: { type: "fired" },
      action: { type: "code", state: { text: "fixture contents" } },
    })
  }),
)
