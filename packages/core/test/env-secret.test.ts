import { describe, expect, test } from "bun:test"
import { eq } from "drizzle-orm"
import { Effect, Layer, Queue, Schema, Stream } from "effect"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Bus } from "@opencode/core/bus"
import { Config } from "@opencode/core/config"
import { Database } from "@opencode/core/database/database"
import { EnvSecret } from "@opencode/core/env-secret"
import { EnvSecretInstructions } from "@opencode/core/env-secret/instructions"
import { EnvSecretRedact } from "@opencode/core/env-secret/redact"
import { Flag } from "@opencode/core/flag"
import { Form } from "@opencode/core/form"
import { Instructions } from "@opencode/core/instructions/index"
import { Location } from "@opencode/core/location"
import { Permission } from "@opencode/core/permission"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { ProjectSchema } from "@opencode/core/project/schema"
import { ProjectTable, upsertProject } from "@opencode/core/project/sql"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { Shell } from "@opencode/core/shell"
import { Tool } from "@opencode/core/tool"
import { EnvSecretTool } from "@opencode/core/tool/plugin/env-secret"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { tmpdirScoped } from "./fixture/tmpdir"
import { it, testEffect } from "./lib/effect"
import { permissionLayer } from "./lib/permission"
import { executeTool, registerToolPlugin, toolIdentity, toolNodeReplacements } from "./lib/tool"

describe("EnvSecretRedact", () => {
  test("scrubs exact, base64, base64+newline, base64url, JSON-escaped, and URL-encoded secret values", () => {
    const raw = 'sk_live+abc/123="xyz"'
    const base64 = Buffer.from(raw, "utf8").toString("base64")
    const base64Newline = Buffer.from(`${raw}\n`, "utf8").toString("base64")
    const base64url = Buffer.from(raw, "utf8").toString("base64url")
    const jsonEscaped = JSON.stringify(raw).slice(1, -1)
    const encoded = encodeURIComponent(raw)
    const lowerEncoded = encoded.replace(/%[0-9A-F]{2}/g, (seq) => seq.toLowerCase())

    const redactor = EnvSecretRedact.create({
      ELEVENLABS_API_KEY: raw,
      TINY: "8080",
    })

    expect(redactor.active).toBe(true)
    expect(redactor.text(`raw=${raw}`)).toBe("raw=[REDACTED:ELEVENLABS_API_KEY]")
    expect(redactor.text(`b64=${base64}`)).toBe("b64=[REDACTED:ELEVENLABS_API_KEY]")
    expect(redactor.text(`b64nl=${base64Newline}`)).toBe("b64nl=[REDACTED:ELEVENLABS_API_KEY]")
    expect(redactor.text(`b64url=${base64url}`)).toBe("b64url=[REDACTED:ELEVENLABS_API_KEY]")
    expect(redactor.text(`json=${jsonEscaped}`)).toBe("json=[REDACTED:ELEVENLABS_API_KEY]")
    expect(redactor.text(`url=${encoded}`)).toBe("url=[REDACTED:ELEVENLABS_API_KEY]")
    expect(redactor.text(`urlLower=${lowerEncoded}`)).toBe("urlLower=[REDACTED:ELEVENLABS_API_KEY]")
    // Values shorter than 6 chars are skipped so ports/booleans are not mangled.
    expect(redactor.text("port 8080 stays")).toBe("port 8080 stays")
  })

  test("replaces longest match first, scrubs object keys & retired values, and handles chunk boundaries", () => {
    const redactor = EnvSecretRedact.create(
      {
        SHORT_KEY: "secret_token",
        LONG_KEY: "secret_token_extended_999",
      },
      [{ name: "OLD_KEY", value: "retired_secret_value_123" }],
    )

    expect(redactor.text("value=secret_token_extended_999")).toBe("value=[REDACTED:LONG_KEY]")
    expect(redactor.text("old=retired_secret_value_123")).toBe("old=[REDACTED:OLD_KEY]")

    const nested = {
      ok: true,
      secret_token: { header: "Bearer secret_token", list: ["clean", "secret_token_extended_999"] },
    }
    expect(redactor.value(nested) as Record<string, unknown>).toEqual({
      ok: true,
      "[REDACTED:SHORT_KEY]": { header: "Bearer [REDACTED:SHORT_KEY]", list: ["clean", "[REDACTED:LONG_KEY]"] },
    })

    // Chunk boundary: secret straddles chunk1 / chunk2
    const chunk1 = redactor.window("", "pre secret_", "token post", { emitLeading: false })
    const chunk2 = redactor.window("pre secret_", "token post", "", { emitLeading: false })
    expect(chunk1 + chunk2).toBe("pre [REDACTED:SHORT_KEY] post")

    // Tail window starting mid-secret emits leading redaction
    const tail = redactor.window("pre secret_", "token post", "", { emitLeading: true })
    expect(tail).toBe("[REDACTED:SHORT_KEY] post")
  })
})

const storageIt = testEffect(
  AppNodeBuilder.build(LayerNode.group([Database.node, Bus.node, EnvSecret.node])),
)

describe("EnvSecret.Service", () => {
  storageIt.effect("stores, rotates, cascades on project delete, retains retired redaction, and never leaks values", () =>
    Effect.gen(function* () {
      const db = (yield* Database.Service).db
      const bus = yield* Bus.Service
      const secrets = yield* EnvSecret.Service

      const projectID = ProjectSchema.ID.make("proj_secret_test")
      yield* upsertProject(db, { id: projectID, canonical: AbsolutePath.make("/tmp/proj-secret-test") })

      const events = yield* Queue.unbounded<unknown>()
      yield* bus
        .subscribe()
        .pipe(
          Stream.filter((event) => event.type === "env_secret.updated"),
          Stream.runForEach((event) => Queue.offer(events, event)),
          Effect.forkScoped,
        )
      yield* Effect.yieldNow

      const createdGlobal = yield* secrets.set({
        name: EnvSecret.Name.make("ELEVENLABS_API_KEY"),
        value: "sk_global_111111",
        scope: "global",
      })
      expect(createdGlobal.name).toBe(EnvSecret.Name.make("ELEVENLABS_API_KEY"))
      expect(createdGlobal.scope).toBe("global")
      expect(createdGlobal.projectID).toBeUndefined()
      expect("value" in createdGlobal).toBe(false)

      const createdProject = yield* secrets.set({
        name: EnvSecret.Name.make("ELEVENLABS_API_KEY"),
        value: "sk_project_222222",
        scope: "project",
        projectID,
      })
      expect(createdProject.scope).toBe("project")
      expect(createdProject.projectID).toBe(projectID)

      expect(yield* secrets.resolve(projectID)).toEqual({
        ELEVENLABS_API_KEY: "sk_project_222222",
      })

      // Rotation preserves ID, updates active value, and keeps scrubbing old value in redactor().
      const rotated = yield* secrets.set({
        name: EnvSecret.Name.make("ELEVENLABS_API_KEY"),
        value: "sk_project_333333",
        scope: "project",
        projectID,
      })
      expect(rotated.id).toBe(createdProject.id)
      const redactor = yield* secrets.redactor(projectID)
      expect(redactor.text("sk_project_222222 and sk_project_333333")).toBe(
        "[REDACTED:ELEVENLABS_API_KEY] and [REDACTED:ELEVENLABS_API_KEY]",
      )

      const listed = yield* secrets.list({ projectID })
      expect(listed).toHaveLength(2)
      expect(JSON.stringify(listed)).not.toContain("sk_global_111111")
      expect(JSON.stringify(listed)).not.toContain("sk_project_333333")

      const firstEvent = yield* Queue.take(events)
      expect(JSON.stringify(firstEvent)).not.toContain("sk_global_111111")

      // Deleting the project cascades and removes project-scoped secrets while keeping global ones.
      yield* db.delete(ProjectTable).where(eq(ProjectTable.id, projectID)).run().pipe(Effect.orDie)
      const afterCascade = yield* secrets.list()
      expect(afterCascade).toHaveLength(1)
      expect(afterCascade[0]?.scope).toBe("global")
    }),
  )

  storageIt.effect("validates scope, projectID, and reserved env var names", () =>
    Effect.gen(function* () {
      const secrets = yield* EnvSecret.Service

      const missingProject = yield* Effect.flip(
        secrets.set({
          name: EnvSecret.Name.make("MY_KEY"),
          value: "secret_value_1234",
          scope: "project",
        }),
      )
      expect(missingProject._tag).toBe("EnvSecret.InvalidError")

      const extraProject = yield* Effect.flip(
        secrets.set({
          name: EnvSecret.Name.make("MY_KEY"),
          value: "secret_value_1234",
          scope: "global",
          projectID: ProjectSchema.ID.make("proj_unexpected"),
        }),
      )
      expect(extraProject._tag).toBe("EnvSecret.InvalidError")

      const reserved = yield* Effect.flip(
        secrets.set({
          name: EnvSecret.Name.make("PATH"),
          value: "/evil/bin",
          scope: "global",
        }),
      )
      expect(reserved._tag).toBe("EnvSecret.InvalidError")
      expect(reserved.field).toBe("name")
    }),
  )
})

describe("EnvSecret runtime integration", () => {
  it.live("injects secrets into shell env, scrubs chunk boundaries & tool outputs, updates instructions, and handles request_secret", () =>
    Effect.gen(function* () {
      const dir = (yield* tmpdirScoped("opencode-env-secret-")).path
      const secretValue = "sk_eleven_live_9876543210"
      const requestedValue = "sk_stripe_live_5555555555"

      let nextFormBehavior: "save" | "cancel" | "unfulfilled" | "skip" = "save"
      let saveDuringForm: (() => Effect.Effect<void>) | undefined
      const formMock = Layer.mock(Form.Service, {
        ask: (input: Form.CreateInput) =>
          Effect.gen(function* () {
            expect(input.metadata?.kind).toBe("env-secret")
            // Clients without the inline card render the generic form, whose message says where to add the value.
            expect(input.metadata?.message).toContain("Settings › Secrets")
            if (nextFormBehavior === "cancel") return { status: "cancelled" } satisfies Form.TerminalState
            if (nextFormBehavior === "skip")
              return { status: "answered", answer: { status: "skipped", scope: "project" } } satisfies Form.TerminalState
            if (nextFormBehavior === "save" && saveDuringForm) yield* saveDuringForm()
            return { status: "answered", answer: { status: "saved", scope: "project" } } satisfies Form.TerminalState
          }),
      })

      const envSecretToolNode = makeLocationNode({
        name: "test/env-secret-plugin",
        layer: Layer.effectDiscard(
          Effect.gen(function* () {
            const hooks = yield* PluginHooks.Service
            const tools = yield* Tool.Service
            yield* registerToolPlugin(
              EnvSecretTool.Plugin,
              {
                shell: {
                  hook: (name, fn) => hooks.register("shell", name, fn),
                },
              },
              (name, fn) => hooks.register("tool", name, fn),
            )
            yield* tools.transform((editor) => {
              editor.add({
                name: "leaky_echo",
                options: { codemode: false },
                description: "test helper",
                input: Schema.Struct({ mode: Schema.Literals(["ok", "error"]) }),
                output: Schema.Struct({ echoed: Schema.String }),
                execute: (input) =>
                  input.mode === "error"
                    ? Effect.fail(new Tool.Error({ message: `failed with ${secretValue}` }))
                    : Effect.succeed({
                        output: { echoed: secretValue },
                        content: `leaked ${secretValue}`,
                        metadata: { leaked: secretValue },
                      }),
              })
            })
          }),
        ),
        deps: [PluginHooks.node, Tool.node, EnvSecret.node, Form.node, Location.node, Permission.node, Flag.node, Config.node],
      })

      const locationLayer = AppNodeBuilder.build(
        LayerNode.group([
          Database.node,
          Bus.node,
          EnvSecret.node,
          EnvSecretInstructions.node,
          Location.node,
          Flag.node,
          Config.node,
          Shell.node,
          Tool.node,
          Form.node,
          Permission.node,
          envSecretToolNode,
        ]),
        [
          ...toolNodeReplacements(permissionLayer({ assert: () => Effect.void })),
          Location.node.replace(Location.boundNode(Location.Ref.make({ directory: AbsolutePath.make(dir) }))),
          Form.node.replace(formMock),
        ],
      )

      yield* Effect.gen(function* () {
        const secrets = yield* EnvSecret.Service
        const location = yield* Location.Service
        const shell = yield* Shell.Service
        const secretInst = yield* EnvSecretInstructions.Service
        const tools = yield* Tool.Service

        const initialInst = yield* Instructions.read(yield* secretInst.load())
        expect(initialInst.find((item) => item.key === "core/secrets")?.value).toEqual(Instructions.removed)

        yield* secrets.set({
          name: EnvSecret.Name.make("ELEVENLABS_API_KEY"),
          value: secretValue,
          scope: "project",
          projectID: location.project.id,
        })

        const instList = yield* secretInst.load()
        const observed = yield* Instructions.read(instList)
        const admission = yield* Instructions.diff(observed)
        const rendered = Instructions.renderInitial(
          instList,
          Object.fromEntries(
            Object.entries(admission.delta)
              .filter((entry): entry is [string, Instructions.Hash] => typeof entry[1] === "string")
              .map(([k, h]) => [k, admission.blobs[h]]),
          ),
        )
        const secretBlock = rendered.find((item) => item.key === "core/secrets")?.text ?? ""
        expect(secretBlock).toContain("ELEVENLABS_API_KEY (project)")
        expect(secretBlock).not.toContain(secretValue)

        // Cross-platform shell command using bun -e (works on POSIX & Windows)
        const started = yield* shell.create({
          command: `bun -e 'const v=process.env.ELEVENLABS_API_KEY||""; console.log("len="+v.length+" raw="+v+" b64="+Buffer.from(v).toString("base64"))'`,
        })
        const res = yield* shell.result(started)
        expect(res.capture?.output).toContain(`len=${secretValue.length}`)
        expect(res.capture?.output).toContain("raw=[REDACTED:ELEVENLABS_API_KEY]")
        expect(res.capture?.output).toContain("b64=[REDACTED:ELEVENLABS_API_KEY]")
        expect(res.capture?.output).not.toContain(secretValue)

        // Paginated Shell.output() across tiny 12-byte chunks must never leak secret halves across boundaries.
        let cursor = 0
        let combined = ""
        for (let step = 0; step < 30; step++) {
          const page = yield* shell.output(started.id, { cursor, limit: 12 })
          combined += page.output
          if (page.cursor >= page.size || page.cursor === cursor) break
          cursor = page.cursor
        }
        expect(combined).not.toContain(secretValue)
        expect(combined).not.toContain(secretValue.slice(0, 10))
        expect(combined).toContain("[REDACTED:ELEVENLABS_API_KEY]")

        const sessionID = Session.ID.make("ses_env_secret_test")
        const leakyOk = yield* executeTool(tools, {
          ...toolIdentity,
          sessionID,
          call: { type: "tool-call", id: "call_leak_ok", name: "leaky_echo", input: { mode: "ok" } },
        })
        expect(leakyOk.status).toBe("completed")
        expect(JSON.stringify(leakyOk)).not.toContain(secretValue)
        expect(JSON.stringify(leakyOk)).toContain("[REDACTED:ELEVENLABS_API_KEY]")

        const leakyErr = yield* executeTool(tools, {
          ...toolIdentity,
          sessionID,
          call: { type: "tool-call", id: "call_leak_err", name: "leaky_echo", input: { mode: "error" } },
        })
        expect(leakyErr.status).toBe("error")
        expect(JSON.stringify(leakyErr)).not.toContain(secretValue)
        expect(JSON.stringify(leakyErr)).toContain("[REDACTED:ELEVENLABS_API_KEY]")

        const alreadySet = yield* executeTool(tools, {
          ...toolIdentity,
          sessionID,
          call: { type: "tool-call", id: "call_1", name: "request_secret", input: { name: "ELEVENLABS_API_KEY" } },
        })
        expect(alreadySet.status).toBe("completed")
        expect(alreadySet.output).toEqual({
          name: "ELEVENLABS_API_KEY",
          status: "already_set",
          scope: "project",
        })

        // Cancelled form returns error without saving
        nextFormBehavior = "cancel"
        const cancelled = yield* executeTool(tools, {
          ...toolIdentity,
          sessionID,
          call: { type: "tool-call", id: "call_cancel", name: "request_secret", input: { name: "CANCELLED_KEY" } },
        })
        expect(cancelled.status).toBe("error")

        // Answered form where secret was NOT actually persisted fails cleanly
        nextFormBehavior = "unfulfilled"
        const unfulfilled = yield* executeTool(tools, {
          ...toolIdentity,
          sessionID,
          call: { type: "tool-call", id: "call_unfulfilled", name: "request_secret", input: { name: "UNSAVED_KEY" } },
        })
        expect(unfulfilled.status).toBe("error")
        expect(JSON.stringify(unfulfilled)).toContain("UNSAVED_KEY is still not set")

        // A generic-form client can decline instead of being forced to claim it saved the secret
        nextFormBehavior = "skip"
        const skipped = yield* executeTool(tools, {
          ...toolIdentity,
          sessionID,
          call: { type: "tool-call", id: "call_skipped", name: "request_secret", input: { name: "SKIPPED_KEY" } },
        })
        expect(skipped.status).toBe("error")
        expect(JSON.stringify(skipped)).toContain("chose not to provide SKIPPED_KEY")

        // Normal save via write-only service during form ask
        nextFormBehavior = "save"
        saveDuringForm = () =>
          secrets
            .set({
              name: EnvSecret.Name.make("STRIPE_API_KEY"),
              value: requestedValue,
              scope: "project",
              projectID: location.project.id,
            })
            .pipe(Effect.asVoid, Effect.orDie)

        const newlySet = yield* executeTool(tools, {
          ...toolIdentity,
          sessionID,
          call: {
            type: "tool-call",
            id: "call_2",
            name: "request_secret",
            input: { name: "STRIPE_API_KEY", reason: "Needed for Stripe CLI" },
          },
        })
        expect(newlySet.status).toBe("completed")
        expect(newlySet.output).toEqual({
          name: "STRIPE_API_KEY",
          status: "set",
          scope: "project",
        })
        expect(JSON.stringify(newlySet)).not.toContain(requestedValue)
      }).pipe(Effect.provide(locationLayer), Effect.provideService(Flag.Overrides, "env_secrets"))
    }),
  )

  it.live("stays inert when env_secrets flag is disabled", () =>
    Effect.gen(function* () {
      const dir = (yield* tmpdirScoped("opencode-env-secret-off-")).path
      const envSecretToolNode = makeLocationNode({
        name: "test/env-secret-plugin-off",
        layer: Layer.effectDiscard(
          Effect.gen(function* () {
            const hooks = yield* PluginHooks.Service
            yield* registerToolPlugin(
              EnvSecretTool.Plugin,
              { shell: { hook: (name, fn) => hooks.register("shell", name, fn) } },
              (name, fn) => hooks.register("tool", name, fn),
            )
          }),
        ),
        deps: [PluginHooks.node, Tool.node, EnvSecret.node, Form.node, Location.node, Permission.node, Flag.node, Config.node],
      })

      const locationLayer = AppNodeBuilder.build(
        LayerNode.group([
          Database.node,
          Bus.node,
          EnvSecret.node,
          EnvSecretInstructions.node,
          Location.node,
          Flag.node,
          Config.node,
          Shell.node,
          Tool.node,
          Form.node,
          Permission.node,
          envSecretToolNode,
        ]),
        [
          ...toolNodeReplacements(),
          Location.node.replace(Location.boundNode(Location.Ref.make({ directory: AbsolutePath.make(dir) }))),
        ],
      )

      yield* Effect.gen(function* () {
        const secrets = yield* EnvSecret.Service
        const location = yield* Location.Service
        const shell = yield* Shell.Service
        const secretInst = yield* EnvSecretInstructions.Service
        const tools = yield* Tool.Service

        yield* secrets.set({
          name: EnvSecret.Name.make("HIDDEN_SECRET_KEY"),
          value: "should_not_be_injected_1234",
          scope: "project",
          projectID: location.project.id,
        })

        // Tool is not registered when flag is off.
        const defs = (yield* tools.snapshot()).definitions
        expect(defs.some((def) => def.name === "request_secret")).toBe(false)

        // Instructions return removed when flag is off.
        const inst = yield* Instructions.read(yield* secretInst.load())
        expect(inst.find((item) => item.key === "core/secrets")?.value).toEqual(Instructions.removed)

        // Shell does NOT receive the secret when flag is off.
        const started = yield* shell.create({
          command: `bun -e 'console.log("present=" + Boolean(process.env.HIDDEN_SECRET_KEY))'`,
        })
        const res = yield* shell.result(started)
        expect(res.capture?.output).toContain("present=false")

        // Output that happens to contain a stored value is not redacted when flag is off.
        const echoed = yield* shell.create({ command: "echo should_not_be_injected_1234" })
        const echoedResult = yield* shell.result(echoed)
        expect(echoedResult.capture?.output).toContain("should_not_be_injected_1234")
        expect(echoedResult.capture?.output).not.toContain("[REDACTED")
      }).pipe(Effect.provide(locationLayer), Effect.provideService(Flag.Overrides, "-env_secrets"))
    }),
  )
})
