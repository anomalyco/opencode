import { describe, expect, test } from "bun:test"
import { Effect, Layer, Queue, Schema, Stream } from "effect"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Bus } from "@opencode/core/bus"
import { Config } from "@opencode/core/config"
import { Database } from "@opencode/core/database/database"
import { EnvSecret } from "@opencode/core/env-secret"
import { EnvSecretRedact } from "@opencode/core/env-secret/redact"
import { Flag } from "@opencode/core/flag"
import { Form } from "@opencode/core/form"
import { InstructionBuiltIns } from "@opencode/core/instructions/builtins"
import { Instructions } from "@opencode/core/instructions/index"
import { Location } from "@opencode/core/location"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { ProjectSchema } from "@opencode/core/project/schema"
import { upsertProject } from "@opencode/core/project/sql"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { Shell } from "@opencode/core/shell"
import { Tool } from "@opencode/core/tool"
import { EnvSecretTool } from "@opencode/core/tool/plugin/env-secret"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { tmpdirScoped } from "./fixture/tmpdir"
import { it, testEffect } from "./lib/effect"
import { executeTool, registerToolPlugin, toolIdentity, toolNodeReplacements } from "./lib/tool"

describe("EnvSecretRedact", () => {
  test("scrubs exact, base64, base64url, and URL-encoded secret values", () => {
    const raw = "sk_live+abc/123=xyz"
    const base64 = Buffer.from(raw, "utf8").toString("base64")
    const base64url = Buffer.from(raw, "utf8").toString("base64url")
    const encoded = encodeURIComponent(raw)
    const lowerEncoded = encoded.replace(/%[0-9A-F]{2}/g, (seq) => seq.toLowerCase())

    const redactor = EnvSecretRedact.create({
      ELEVENLABS_API_KEY: raw,
      TINY: "abc",
    })

    expect(redactor.active).toBe(true)
    expect(redactor.text(`raw=${raw}`)).toBe("raw=[REDACTED:ELEVENLABS_API_KEY]")
    expect(redactor.text(`b64=${base64}`)).toBe("b64=[REDACTED:ELEVENLABS_API_KEY]")
    expect(redactor.text(`b64url=${base64url}`)).toBe("b64url=[REDACTED:ELEVENLABS_API_KEY]")
    expect(redactor.text(`url=${encoded}`)).toBe("url=[REDACTED:ELEVENLABS_API_KEY]")
    expect(redactor.text(`urlLower=${lowerEncoded}`)).toBe("urlLower=[REDACTED:ELEVENLABS_API_KEY]")
    // Values shorter than 4 chars are skipped so normal text is not mangled.
    expect(redactor.text("abc should stay")).toBe("abc should stay")
  })

  test("replaces longest matching secret first and scrubs nested objects", () => {
    const redactor = EnvSecretRedact.create({
      SHORT_KEY: "secret_token",
      LONG_KEY: "secret_token_extended_999",
    })

    expect(redactor.text("value=secret_token_extended_999")).toBe("value=[REDACTED:LONG_KEY]")

    const nested = {
      ok: true,
      nested: { header: "Bearer secret_token", list: ["clean", "secret_token_extended_999"] },
    }
    expect(redactor.value(nested)).toEqual({
      ok: true,
      nested: { header: "Bearer [REDACTED:SHORT_KEY]", list: ["clean", "[REDACTED:LONG_KEY]"] },
    })

    const untouched = { a: "nothing sensitive", count: 42 }
    expect(redactor.value(untouched)).toBe(untouched)
  })
})

const storageIt = testEffect(
  AppNodeBuilder.build(LayerNode.group([Database.node, Bus.node, EnvSecret.node])),
)

describe("EnvSecret.Service", () => {
  storageIt.effect("stores global and project secrets, rotates values, and never exposes values in list or events", () =>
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

      // Project scope overrides global scope in resolve().
      expect(yield* secrets.resolve(projectID)).toEqual({
        ELEVENLABS_API_KEY: "sk_project_222222",
      })

      // Rotation preserves ID and updates value.
      const rotated = yield* secrets.set({
        name: EnvSecret.Name.make("ELEVENLABS_API_KEY"),
        value: "sk_project_333333",
        scope: "project",
        projectID,
      })
      expect(rotated.id).toBe(createdProject.id)
      expect(yield* secrets.resolve(projectID)).toEqual({
        ELEVENLABS_API_KEY: "sk_project_333333",
      })

      // list() never contains raw secret values.
      const listed = yield* secrets.list({ projectID })
      expect(listed).toHaveLength(2)
      expect(JSON.stringify(listed)).not.toContain("sk_global_111111")
      expect(JSON.stringify(listed)).not.toContain("sk_project_333333")

      // Events never contain raw secret values.
      const firstEvent = yield* Queue.take(events)
      expect(JSON.stringify(firstEvent)).not.toContain("sk_global_111111")

      // Removing project secret falls back to global.
      yield* secrets.remove({ name: EnvSecret.Name.make("ELEVENLABS_API_KEY"), scope: "project", projectID })
      expect(yield* secrets.resolve(projectID)).toEqual({
        ELEVENLABS_API_KEY: "sk_global_111111",
      })
    }),
  )

  storageIt.effect("validates scope and projectID combinations", () =>
    Effect.gen(function* () {
      const secrets = yield* EnvSecret.Service

      const missingProject = yield* Effect.flip(
        secrets.set({
          name: EnvSecret.Name.make("MY_KEY"),
          value: "secret_value",
          scope: "project",
        }),
      )
      expect(missingProject._tag).toBe("EnvSecret.InvalidError")

      const extraProject = yield* Effect.flip(
        secrets.set({
          name: EnvSecret.Name.make("MY_KEY"),
          value: "secret_value",
          scope: "global",
          projectID: ProjectSchema.ID.make("proj_unexpected"),
        }),
      )
      expect(extraProject._tag).toBe("EnvSecret.InvalidError")
    }),
  )
})

describe("EnvSecret runtime integration", () => {
  it.live("injects secrets into shell env, scrubs shell output, updates instructions, and handles request_secret", () =>
    Effect.gen(function* () {
      const dir = (yield* tmpdirScoped("opencode-env-secret-")).path
      const secretValue = "sk_eleven_live_9876543210"
      const requestedValue = "sk_stripe_live_5555555555"

      let savedDuringForm: (() => Effect.Effect<void>) | undefined
      const formMock = Layer.mock(Form.Service, {
        ask: (input: Form.CreateInput) =>
          Effect.gen(function* () {
            expect(input.metadata?.kind).toBe("env-secret")
            expect(input.metadata?.name).toBe("STRIPE_API_KEY")
            if (savedDuringForm) yield* savedDuringForm()
            // Form reply carries ONLY non-secret status metadata.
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
            // Register a leaky tool to verify tool.execute.after scrubs non-shell outputs and errors too.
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
        deps: [PluginHooks.node, Tool.node, EnvSecret.node, Form.node, Location.node, Flag.node, Config.node],
      })

      const locationLayer = AppNodeBuilder.build(
        LayerNode.group([
          Database.node,
          Bus.node,
          EnvSecret.node,
          Location.node,
          Flag.node,
          Config.node,
          Shell.node,
          InstructionBuiltIns.node,
          Tool.node,
          Form.node,
          envSecretToolNode,
        ]),
        [
          ...toolNodeReplacements(),
          Location.node.replace(Location.boundNode(Location.Ref.make({ directory: AbsolutePath.make(dir) }))),
          Form.node.replace(formMock),
        ],
      )

      yield* Effect.gen(function* () {
        const secrets = yield* EnvSecret.Service
        const location = yield* Location.Service
        const shell = yield* Shell.Service
        const builtins = yield* InstructionBuiltIns.Service
        const tools = yield* Tool.Service

        // Initially no secrets: core/secrets returns removed (empty).
        const initialInst = yield* Instructions.read(yield* builtins.load())
        const secretInstBefore = initialInst.find((item) => item.key === "core/secrets")
        expect(secretInstBefore?.value).toEqual(Instructions.removed)

        // Set ELEVENLABS_API_KEY at project scope.
        yield* secrets.set({
          name: EnvSecret.Name.make("ELEVENLABS_API_KEY"),
          value: secretValue,
          scope: "project",
          projectID: location.project.id,
        })

        // core/secrets now advertises ONLY the name and scope, never the value.
        const instList = yield* builtins.load()
        const observed = yield* Instructions.read(instList)
        const admission = yield* Instructions.diff(observed)
        const rendered = Instructions.renderInitial(instList, Object.fromEntries(
          Object.entries(admission.delta)
            .filter((entry): entry is [string, Instructions.Hash] => typeof entry[1] === "string")
            .map(([k, h]) => [k, admission.blobs[h]]),
        ))
        const secretBlock = rendered.find((item) => item.key === "core/secrets")?.text ?? ""
        expect(secretBlock).toContain("ELEVENLABS_API_KEY (project)")
        expect(secretBlock).not.toContain(secretValue)

        // Shell command receives ELEVENLABS_API_KEY in process.env AND output is scrubbed!
        const started = yield* shell.create({
          command: `printf "len=%s raw=%s b64=%s\\n" "\${#ELEVENLABS_API_KEY}" "$ELEVENLABS_API_KEY" "$(printf '%s' "$ELEVENLABS_API_KEY" | base64 | tr -d '\\n')"`,
        })
        const res = yield* shell.result(started)
        expect(res.capture?.output).toContain(`len=${secretValue.length}`)
        expect(res.capture?.output).toContain("raw=[REDACTED:ELEVENLABS_API_KEY]")
        expect(res.capture?.output).toContain("b64=[REDACTED:ELEVENLABS_API_KEY]")
        expect(res.capture?.output).not.toContain(secretValue)

        // Live Shell.output() also scrubs.
        const live = yield* shell.output(started.id)
        expect(live.output).not.toContain(secretValue)
        expect(live.output).toContain("[REDACTED:ELEVENLABS_API_KEY]")

        // Non-shell tool outputs and error messages are scrubbed by tool.execute.after.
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

        // request_secret returns already_set for ELEVENLABS_API_KEY without prompting.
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
        expect(JSON.stringify(alreadySet)).not.toContain(secretValue)

        // request_secret for missing STRIPE_API_KEY saves via write-only service during form ask.
        savedDuringForm = () =>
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
})