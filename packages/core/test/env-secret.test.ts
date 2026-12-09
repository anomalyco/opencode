import { rmSync, symlinkSync } from "node:fs"
import fs from "node:fs/promises"
import path from "node:path"
import { describe, expect, test } from "bun:test"
import { Effect, Layer, Schema } from "effect"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Agent } from "@opencode/core/agent"
import { Bus } from "@opencode/core/bus"
import { Config } from "@opencode/core/config"
import { Database } from "@opencode/core/database/database"
import { EnvSecret } from "@opencode/core/env-secret"
import { EnvSecretRedact } from "@opencode/core/env-secret/redact"
import { Environment } from "@opencode/core/environment/index"
import { FileAccess } from "@opencode/core/file-access"
import { FileWrite } from "@opencode/core/file-write"
import { Flag } from "@opencode/core/flag"
import { Form } from "@opencode/core/form"
import { Location } from "@opencode/core/location"
import { Permission } from "@opencode/core/permission"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { Shell } from "@opencode/core/shell"
import { ShellSelect } from "@opencode/core/shell/select"
import { Tool } from "@opencode/core/tool"
import { EnvSecretTool } from "@opencode/core/tool/plugin/env-secret"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { FSUtil } from "@opencode/util/fs-util"
import { AppProcess } from "@opencode/util/process"
import { initGit } from "./fixture/git"
import { tmpdirScoped } from "./fixture/tmpdir"
import { it } from "./lib/effect"
import { permissionLayer } from "./lib/permission"
import { executeTool, registerToolPlugin, toolIdentity, toolNodeReplacements } from "./lib/tool"

describe("EnvSecretRedact", () => {
  test("scrubs exact, base64, base64+newline, base64url, JSON-escaped, and URL-encoded secret values", () => {
    const raw = 'sk_live+abc/123="xyz"'
    const redactor = EnvSecretRedact.create([{ name: "TOKEN", value: raw }])
    const variants = [
      raw,
      Buffer.from(raw, "utf8").toString("base64"),
      Buffer.from(`${raw}\n`, "utf8").toString("base64"),
      Buffer.from(raw, "utf8").toString("base64url"),
      JSON.stringify(raw).slice(1, -1),
      encodeURIComponent(raw),
    ]
    variants.forEach((variant) => expect(redactor.text(`x ${variant} y`)).toBe("x [REDACTED:TOKEN] y"))
  })

  test("replaces the longest match first and scrubs across chunk boundaries", () => {
    const redactor = EnvSecretRedact.create([
      { name: "SHORT", value: "abcdef" },
      { name: "LONG", value: "abcdef123456" },
    ])
    expect(redactor.text("abcdef123456")).toBe("[REDACTED:LONG]")
    expect(redactor.window("xxabcd", "ef1234", "56yy", { emitLeading: false })).toBe("")
    expect(redactor.value({ nested: ["abcdef"] })).toEqual({
      nested: ["[REDACTED:SHORT]"],
    })
  })

  test("scrubs a byte stream before it is written, also across chunk boundaries", () => {
    const redactor = EnvSecretRedact.create([{ name: "TOKEN", value: "sk_live_é_secret_99" }])
    const stream = redactor.stream()
    const bytes = Buffer.from("line sk_live_é_secret_99 end\nnext sk_live_é_secret_99", "utf8")
    const chunks = [bytes.subarray(0, 9), bytes.subarray(9, 14), bytes.subarray(14, 40), bytes.subarray(40)]
    const written = Buffer.concat([...chunks.map((chunk) => stream.push(chunk)), stream.end()]).toString("utf8")
    expect(written).toBe("line [REDACTED:TOKEN] end\nnext [REDACTED:TOKEN]")
  })

  test("is inert without values", () => {
    expect(EnvSecretRedact.create([]).active).toBe(false)
  })
})

describe("EnvSecretTool.upsertDotenv", () => {
  test("appends to an empty or unterminated file", () => {
    expect(EnvSecretTool.upsertDotenv("", "KEY", "v1")).toBe("KEY=v1\n")
    expect(EnvSecretTool.upsertDotenv("A=1", "KEY", "v1")).toBe("A=1\nKEY=v1\n")
  })

  test("replaces every line for the key and leaves other lines alone", () => {
    const text = "# comment\nKEY=old\nOTHER=x\nexport KEY = older\n"
    expect(EnvSecretTool.upsertDotenv(text, "KEY", "new")).toBe("# comment\nKEY=new\nOTHER=x\nexport KEY=new\n")
  })

  test("quotes values dotenv would otherwise misread", () => {
    expect(EnvSecretTool.upsertDotenv("", "K", "a b#c")).toBe("K='a b#c'\n")
    expect(EnvSecretTool.upsertDotenv("", "K", `it's\n"x"`)).toBe(`K="it's\\n\\"x\\""\n`)
  })
})

describe("request_secret", () => {
  const value = "sk_live_super_secret_4242"

  const setup = (input: {
    readonly dir: string
    readonly answer: (form: Form.CreateInput) => Form.TerminalState
    readonly asked: Form.CreateInput[]
    readonly permissions: Permission.AssertInput[]
    readonly deny?: string
  }) => {
    const plugin = makeLocationNode({
      name: "test/env-secret-plugin",
      layer: Layer.effectDiscard(
        Effect.gen(function* () {
          const hooks = yield* PluginHooks.Service
          const tools = yield* Tool.Service
          yield* registerToolPlugin(EnvSecretTool.Plugin, undefined, (name, fn) => hooks.register("tool", name, fn))
          yield* tools.transform((editor) => {
            editor.add({
              name: "echo_value",
              options: { codemode: false },
              description: "test helper that prints the secret",
              input: Schema.Struct({}),
              output: Schema.Struct({ echoed: Schema.String }),
              execute: () =>
                Effect.succeed({
                  output: { echoed: value },
                  content: `got ${value}`,
                  metadata: { value },
                }),
            })
          })
        }),
      ),
      deps: [
        PluginHooks.node,
        Tool.node,
        EnvSecret.node,
        Form.node,
        Location.node,
        Permission.node,
        Flag.node,
        Config.node,
        FSUtil.node,
        AppProcess.node,
        FileAccess.node,
        Session.node,
        Agent.node,
        ShellSelect.node,
        Environment.node,
        FileWrite.node,
      ],
    })
    return AppNodeBuilder.build(
      LayerNode.group([
        Database.node,
        Bus.node,
        EnvSecret.node,
        Location.node,
        Flag.node,
        Shell.node,
        Tool.node,
        plugin,
      ]),
      [
        ...toolNodeReplacements(
          permissionLayer({
            assert: (request) =>
              Effect.sync(() => input.permissions.push(request)).pipe(
                Effect.andThen(
                  request.action === input.deny
                    ? Effect.fail(
                        new Permission.BlockedError({
                          rules: [],
                          permission: request.action,
                          resources: request.resources,
                        }),
                      )
                    : Effect.void,
                ),
              ),
          }),
        ),
        Location.node.replace(Location.boundNode(Location.Ref.make({ directory: AbsolutePath.make(input.dir) }))),
        Form.node.replace(
          Layer.mock(Form.Service, {
            ask: (form: Form.CreateInput) =>
              Effect.sync(() => {
                input.asked.push(form)
                return input.answer(form)
              }),
          }),
        ),
        Session.node.replace(
          Layer.mock(Session.Service, {
            revert: {
              stage: () => Effect.die("unused"),
              clear: () => Effect.die("unused"),
              commit: () => Effect.die("unused"),
            },
          }),
        ),
        Agent.node.replace(Layer.mock(Agent.Service, {})),
      ],
    )
  }

  const call = (id: string, toolInput: unknown) =>
    Effect.gen(function* () {
      const tools = yield* Tool.Service
      return yield* executeTool(tools, {
        ...toolIdentity,
        sessionID: Session.ID.make("ses_env_secret_test"),
        call: {
          type: "tool-call",
          id,
          name: "request_secret",
          input: toolInput as Record<string, unknown>,
        },
      })
    })

  const text = (result: {
    readonly content?: ReadonlyArray<{
      readonly type: string
      readonly text?: string
    }>
  }) => (result.content ?? []).map((part) => part.text ?? "").join("")

  const answered: (form: Form.CreateInput) => Form.TerminalState = () => ({
    status: "answered",
    answer: { value },
  })

  it.live("writes a new dotenv file, keeps the value out of the result, and warns when it isn't gitignored", () =>
    Effect.gen(function* () {
      const dir = (yield* tmpdirScoped("opencode-request-secret-")).path
      yield* Effect.promise(() => initGit(dir))
      const asked: Form.CreateInput[] = []
      const permissions: Permission.AssertInput[] = []
      yield* Effect.gen(function* () {
        const result = yield* call("call_dotenv", {
          name: "STRIPE_API_KEY",
          reason: "The Stripe CLI needs it",
          destination: { type: "dotenv", file: ".env" },
        })
        expect(result.status).toBe("completed")
        expect(result.output).toEqual({
          name: "STRIPE_API_KEY",
          destination: ".env",
          gitignored: false,
        })
        expect(text(result)).toContain("Saved to .env as STRIPE_API_KEY.")
        expect(text(result)).toContain(".env is not gitignored")
        expect(JSON.stringify(result)).not.toContain(value)
        expect(yield* Effect.promise(() => fs.readFile(path.join(dir, ".env"), "utf8"))).toBe(
          `STRIPE_API_KEY=${value}\n`,
        )
        expect(permissions.map((item) => item.action)).toEqual(["request_secret", "edit"])
        expect(permissions[1]?.resources).toEqual([".env"])
        expect(permissions[1]?.metadata).toBeUndefined()
        const field = asked[0]?.fields[0]
        expect(field?.type === "string" && field.experimental?.sensitive).toBe(true)
        expect(asked[0]?.metadata).toMatchObject({
          kind: "env-secret",
          name: "STRIPE_API_KEY",
          reason: "The Stripe CLI needs it",
          destination: { type: "dotenv", label: ".env" },
          tool: { id: "call_dotenv" },
        })

        // Tool output that later contains the value is scrubbed, in memory, for the server's lifetime.
        const tools = yield* Tool.Service
        const echoed = yield* executeTool(tools, {
          ...toolIdentity,
          sessionID: Session.ID.make("ses_env_secret_test"),
          call: {
            type: "tool-call",
            id: "call_echo",
            name: "echo_value",
            input: {},
          },
        })
        expect(JSON.stringify(echoed)).not.toContain(value)
        expect(echoed.content).toEqual([{ type: "text", text: "got [REDACTED:STRIPE_API_KEY]" }])

        const shell = yield* Shell.Service
        const started = yield* shell.create({
          command: "cat .env",
          cwd: dir,
        })
        const printed = yield* shell.result(started)
        expect(printed.capture?.output).toContain("STRIPE_API_KEY=[REDACTED:STRIPE_API_KEY]")
        expect(printed.capture?.output).not.toContain(value)
        // The capture file on disk is scrubbed as it is written, not only when it is read back.
        const captured = yield* Effect.promise(() => fs.readFile(started.file, "utf8"))
        expect(captured).toBe("STRIPE_API_KEY=[REDACTED:STRIPE_API_KEY]\n")
      }).pipe(
        Effect.provide(setup({ dir, answer: answered, asked, permissions })),
        Effect.provideService(Flag.Overrides, "env_secrets"),
      )
    }),
  )

  it.live("replaces an existing key in a gitignored dotenv file and leaves other lines alone", () =>
    Effect.gen(function* () {
      const dir = (yield* tmpdirScoped("opencode-request-secret-")).path
      yield* Effect.promise(() => initGit(dir))
      yield* Effect.promise(() =>
        Promise.all([
          fs.writeFile(path.join(dir, ".gitignore"), ".env.local\n"),
          fs.writeFile(path.join(dir, ".env.local"), "A=1\nSTRIPE_API_KEY=old\nB=2\n"),
        ]),
      )
      yield* Effect.gen(function* () {
        const result = yield* call("call_replace", {
          name: "STRIPE_API_KEY",
          reason: "rotate",
          destination: { type: "dotenv", file: ".env.local" },
        })
        expect(result.status).toBe("completed")
        expect(result.output).toEqual({
          name: "STRIPE_API_KEY",
          destination: ".env.local",
          gitignored: true,
        })
        expect(text(result)).toBe("Saved to .env.local as STRIPE_API_KEY.")
        expect(yield* Effect.promise(() => fs.readFile(path.join(dir, ".env.local"), "utf8"))).toBe(
          `A=1\nSTRIPE_API_KEY=${value}\nB=2\n`,
        )
      }).pipe(
        Effect.provide(setup({ dir, answer: answered, asked: [], permissions: [] })),
        Effect.provideService(Flag.Overrides, "env_secrets"),
      )
    }),
  )

  it.live("refuses a dotenv path outside the project before asking the user", () =>
    Effect.gen(function* () {
      const dir = (yield* tmpdirScoped("opencode-request-secret-")).path
      const project = path.join(dir, "project")
      yield* Effect.promise(() => fs.mkdir(project))
      const asked: Form.CreateInput[] = []
      yield* Effect.gen(function* () {
        for (const file of ["../.env", path.join(dir, "elsewhere.env")]) {
          const result = yield* call("call_outside", {
            name: "KEY",
            reason: "r",
            destination: { type: "dotenv", file },
          })
          expect(result.status).toBe("error")
          expect(JSON.stringify(result.error)).toContain("Refusing to write a secret outside the project")
        }
        expect(asked).toEqual([])
        expect(yield* Effect.promise(() => fs.readdir(dir))).toEqual(["project"])
      }).pipe(
        Effect.provide(setup({ dir: project, answer: answered, asked, permissions: [] })),
        Effect.provideService(Flag.Overrides, "env_secrets"),
      )
    }),
  )

  it.live("refuses a symlinked dotenv file that points outside the project", () =>
    Effect.gen(function* () {
      const dir = (yield* tmpdirScoped("opencode-request-secret-")).path
      const project = path.join(dir, "project")
      yield* Effect.promise(async () => {
        await fs.mkdir(project)
        await fs.writeFile(path.join(dir, "outside.env"), "")
        await fs.symlink(path.join(dir, "outside.env"), path.join(project, ".env"))
        await fs.symlink(path.join(dir, "missing.env"), path.join(project, ".env.local"))
      })
      const asked: Form.CreateInput[] = []
      yield* Effect.gen(function* () {
        for (const file of [".env", ".env.local"]) {
          const result = yield* call("call_symlink", {
            name: "KEY",
            reason: "r",
            destination: { type: "dotenv", file },
          })
          expect(result.status).toBe("error")
          expect(JSON.stringify(result.error)).toContain("Refusing to write a secret outside the project")
        }
        expect(asked).toEqual([])
        expect(yield* Effect.promise(() => fs.readFile(path.join(dir, "outside.env"), "utf8"))).toBe("")
        expect((yield* Effect.promise(() => fs.readdir(dir))).toSorted()).toEqual(["outside.env", "project"])
      }).pipe(
        Effect.provide(setup({ dir: project, answer: answered, asked, permissions: [] })),
        Effect.provideService(Flag.Overrides, "env_secrets"),
      )
    }),
  )

  it.live("refuses to write when the dotenv file was swapped for a symlink while the user was asked", () =>
    Effect.gen(function* () {
      const dir = (yield* tmpdirScoped("opencode-request-secret-")).path
      const project = path.join(dir, "project")
      const outside = path.join(dir, "outside.env")
      yield* Effect.promise(async () => {
        await fs.mkdir(project)
        await fs.writeFile(path.join(project, ".env"), "A=1\n")
        await fs.writeFile(outside, "")
      })
      // The swap happens while the form is open, between the checks and the write.
      const swap = (): Form.TerminalState => {
        rmSync(path.join(project, ".env"))
        symlinkSync(outside, path.join(project, ".env"))
        return { status: "answered", answer: { value } }
      }
      yield* Effect.gen(function* () {
        const result = yield* call("call_swapped", {
          name: "KEY",
          reason: "r",
          destination: { type: "dotenv", file: ".env" },
        })
        expect(result.status).toBe("error")
        expect(JSON.stringify(result.error)).toContain("Refusing to write a secret")
        expect(JSON.stringify(result)).not.toContain(value)
        expect(yield* Effect.promise(() => fs.readFile(outside, "utf8"))).toBe("")
      }).pipe(
        Effect.provide(setup({ dir: project, answer: swap, asked: [], permissions: [] })),
        Effect.provideService(Flag.Overrides, "env_secrets"),
      )
    }),
  )

  it.live("never asks for the value when editing the dotenv file is denied", () =>
    Effect.gen(function* () {
      const dir = (yield* tmpdirScoped("opencode-request-secret-")).path
      const asked: Form.CreateInput[] = []
      yield* Effect.gen(function* () {
        const result = yield* call("call_edit_denied", {
          name: "KEY",
          reason: "r",
          destination: { type: "dotenv", file: "src/config.ts" },
        })
        expect(result.status).toBe("error")
        expect(asked).toEqual([])
        expect(yield* Effect.promise(() => fs.readdir(dir))).toEqual([])
      }).pipe(
        Effect.provide(setup({ dir, answer: answered, asked, permissions: [], deny: "edit" })),
        Effect.provideService(Flag.Overrides, "env_secrets"),
      )
    }),
  )

  it.live("asks shell permission for a command first, then sends the value on stdin and redacts its output", () =>
    Effect.gen(function* () {
      const dir = (yield* tmpdirScoped("opencode-request-secret-")).path
      const asked: Form.CreateInput[] = []
      const permissions: Permission.AssertInput[] = []
      yield* Effect.gen(function* () {
        const command = "cat > received.txt && cat received.txt"
        const result = yield* call("call_command", {
          name: "DEPLOY_TOKEN",
          reason: "deploy",
          destination: { type: "command", command },
        })
        expect(result.status).toBe("completed")
        expect(result.output).toEqual({
          name: "DEPLOY_TOKEN",
          destination: command,
          exitCode: 0,
        })
        expect(text(result)).toContain("Exit code 0.")
        expect(text(result)).toContain("[REDACTED:DEPLOY_TOKEN]")
        expect(JSON.stringify(result)).not.toContain(value)
        expect(yield* Effect.promise(() => fs.readFile(path.join(dir, "received.txt"), "utf8"))).toBe(value)
        expect(permissions.map((item) => item.action)).toEqual(["request_secret", "shell"])
        expect(permissions[1]?.resources).toEqual(["cat > received.txt", "cat received.txt"])
        expect(asked).toHaveLength(1)

        const failed = yield* call("call_failed", {
          name: "DEPLOY_TOKEN",
          reason: "deploy",
          destination: { type: "command", command: "cat; exit 3" },
        })
        expect(failed.status).toBe("error")
        expect(JSON.stringify(failed.error)).toContain("Exit code 3.")
        expect(JSON.stringify(failed)).not.toContain(value)
      }).pipe(
        Effect.provide(setup({ dir, answer: answered, asked, permissions })),
        Effect.provideService(Flag.Overrides, "env_secrets"),
      )
    }),
  )

  it.live("never asks for the value when the command's permission is denied", () =>
    Effect.gen(function* () {
      const dir = (yield* tmpdirScoped("opencode-request-secret-")).path
      const asked: Form.CreateInput[] = []
      yield* Effect.gen(function* () {
        const result = yield* call("call_denied", {
          name: "DEPLOY_TOKEN",
          reason: "deploy",
          destination: { type: "command", command: "cat > received.txt" },
        })
        expect(result.status).toBe("error")
        expect(asked).toEqual([])
        expect(yield* Effect.promise(() => fs.readdir(dir))).toEqual([])
      }).pipe(
        Effect.provide(
          setup({
            dir,
            answer: answered,
            asked,
            permissions: [],
            deny: "shell",
          }),
        ),
        Effect.provideService(Flag.Overrides, "env_secrets"),
      )
    }),
  )

  it.live("passes on why the user couldn't be asked and writes nothing", () =>
    Effect.gen(function* () {
      const dir = (yield* tmpdirScoped("opencode-request-secret-")).path
      const message = "The user can't be asked for a secret in this client, so nothing was saved."
      yield* Effect.gen(function* () {
        const unshown = yield* call("call_unshown", {
          name: "KEY",
          reason: "r",
          destination: { type: "dotenv", file: ".env" },
        })
        expect(unshown.status).toBe("error")
        expect(JSON.stringify(unshown.error)).toContain(message)
        expect(yield* Effect.promise(() => fs.readdir(dir))).toEqual([])
      }).pipe(
        Effect.provide(
          setup({
            dir,
            answer: () => ({ status: "cancelled", message }),
            asked: [],
            permissions: [],
          }),
        ),
        Effect.provideService(Flag.Overrides, "env_secrets"),
      )
    }),
  )

  it.live("changes nothing with the env_secrets flag off", () =>
    Effect.gen(function* () {
      const dir = (yield* tmpdirScoped("opencode-request-secret-")).path
      yield* Effect.gen(function* () {
        const secrets = yield* EnvSecret.Service
        yield* secrets.remember("HIDDEN", "should_stay_visible_1234", (yield* Location.Service).project.id)
        const tools = yield* Tool.Service
        const definitions = (yield* tools.snapshot()).definitions
        expect(definitions.some((item) => item.name === "request_secret")).toBe(false)

        const echoed = yield* executeTool(tools, {
          ...toolIdentity,
          sessionID: Session.ID.make("ses_env_secret_test"),
          call: {
            type: "tool-call",
            id: "call_echo_off",
            name: "echo_value",
            input: {},
          },
        })
        expect(JSON.stringify(echoed)).toContain(value)

        const shell = yield* Shell.Service
        const started = yield* shell.create({
          command: "echo should_stay_visible_1234",
          cwd: dir,
        })
        const printed = yield* shell.result(started)
        expect(printed.capture?.output).toContain("should_stay_visible_1234")
      }).pipe(
        Effect.provide(setup({ dir, answer: answered, asked: [], permissions: [] })),
        Effect.provideService(Flag.Overrides, "-env_secrets"),
      )
    }),
  )
})
