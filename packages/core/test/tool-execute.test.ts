import { afterAll, beforeAll, describe, expect, test } from "bun:test"
import fs from "fs/promises"
import path from "path"
import { CodeModeDiffs } from "@opencode/core/codemode/diffs"
import { CodeModeApi } from "@opencode/core/codemode/api"
import { CodeModeRepl } from "@opencode/core/codemode/repl"
import { CodeModeTool } from "@opencode/core/codemode/tool"
import { ai } from "@opencode/ai/effect"
import { openai } from "@opencode/ai/providers"
import { compileRequest } from "../../ai/test/lib/testing"
import { Location } from "@opencode/core/location"
import { AbsolutePath } from "@opencode/core/schema"
import { Permission } from "@opencode/core/permission"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Tool } from "@opencode/core/tool"
import { ToolOutput } from "@opencode/core/tool-output"
import { definition, execute } from "@opencode/core/tool/runtime"
import { Global } from "@opencode/util/global"
import { Agent } from "@opencode/schema/agent"
import { Session } from "@opencode/schema/session"
import { SessionMessage } from "@opencode/schema/session-message"
import type { Info } from "@opencode/schema/tool"
import { Cause, Context, Deferred, Effect, Fiber, Schema } from "effect"
import { TestClock } from "effect/testing"
import { codeModeServices } from "./fixture/codemode"
import { location } from "./fixture/location"
import { tmpdir, withTempDir } from "./fixture/tmpdir"
import { it } from "./lib/effect"
import { permissionService } from "./lib/permission"
import { noToolCalls } from "./lib/tool"
import { languageModel } from "../../ai/test/lib/model"

const context = {
  sessionID: Session.ID.make("ses_execute"),
  agent: Agent.ID.make("build"),
  messageID: SessionMessage.ID.make("msg_execute"),
  id: Tool.CallID.make("call_execute"),
  progress: () => Effect.void,
  tool: noToolCalls,
}

const allowAll = permissionService({ assert: () => Effect.void })

const createCodeMode = (
  tools: ReadonlyMap<string, Info>,
  permission = allowAll,
  services?: Context.Context<CodeModeTool.Services>,
  api?: Context.Context<CodeModeTool.Api>,
) =>
  CodeModeTool.create({
    inventory: { tools },
    mode: { full: services !== undefined, agents: false },
    executeTool: (_, tool, input, context) => execute(tool, input, context),
    permission,
    services,
    api,
  })

test("execute takes raw code as freeform text, and Code Mode calls freeform tools with a string", async () => {
  const input = Schema.Struct({ text: Schema.NonEmptyString })
  const send = {
    name: "send",
    description: "Send text",
    input,
    output: Schema.String,
    execute: ({ text }) => Effect.succeed({ output: text }),
  } satisfies Info<typeof input, typeof Schema.String>
  const tools = new Map<string, Info>([
    ["echo", { ...send, name: "echo" }],
    ["send", { ...send, freeform: { type: "text" } }],
  ])
  const codeMode = createCodeMode(tools)
  expect(codeMode.freeform).toEqual({ type: "text", field: "code" })
  expect(CodeModeTool.catalog({ tools }).tools.map((tool) => "signature" in tool && tool.signature)).toEqual([
    "tools.echo({\n  /** @minLength 1 */\n  text: string,\n}): Promise<string>",
    "tools.send(/** @minLength 1 */ text: string): Promise<string>",
  ])
  const calls = await Effect.runPromise(
    codeMode.execute({ code: 'return [await tools.send("first"), await tools.send({text: "second"})]' }, context),
  )
  expect(JSON.parse(calls.output.output)).toEqual(["first", "second"])
  expect(calls.output.toolCalls.map((call) => call.input)).toEqual([{ text: "first" }, { text: "second" }])

  const failed = await Effect.runPromise(
    codeMode.execute({ code: 'await tools.send("first"); await tools.echo({ text: "" })' }, context),
  )
  expect(failed.output.output).toEndWith(
    'Failed call: echo({"text":""})\n\nThe following tool calls already ran before the script failed:\n- send({"text":"first"})',
  )

  const thrown = await Effect.runPromise(codeMode.execute({ code: 'await tools.send("first"); null.x' }, context))
  expect(thrown.output.output).toEndWith(
    'The following tool calls already ran before the script failed:\n- send({"text":"first"})',
  )
})

test("failed and ran call traces and execute rows redact sensitive tool argument values", async () => {
  const password = "correct-horse-battery-staple"
  const token = "tok_live_sensitive_value"
  const snapshot: Info = {
    name: "snapshot",
    description: "Snapshot a browser tab",
    input: Schema.Struct({ tab: Schema.String }),
    output: Schema.String,
    options: { namespace: "browser", codemode: true },
    execute: () => Effect.succeed({ output: "snapshot" }),
  }
  const store: Info = {
    name: "store",
    description: "Store a credential",
    input: Schema.Struct({
      label: Schema.String,
      password: Schema.String,
      nested: Schema.Struct({ token: Schema.String }),
      items: Schema.Array(Schema.Struct({ secret: Schema.String })),
    }),
    output: Schema.String,
    execute: () => Effect.succeed({ output: "stored" }),
  }
  const shell: Info = {
    name: "shell",
    description: "Run a command",
    input: Schema.Struct({ command: Schema.String }),
    output: Schema.String,
    execute: () => Effect.succeed({ output: "ok" }),
  }
  const fill: Info = {
    name: "fill",
    description: "Fill a browser element",
    input: Schema.Struct({
      tab: Schema.String,
      ref: Schema.String,
      text: Schema.optionalKey(Schema.String),
      value: Schema.optionalKey(Schema.String),
    }),
    output: Schema.String,
    options: { namespace: "browser", codemode: true },
    execute: ({ ref }) =>
      Effect.fail(new Tool.Error({ message: `Element ref ${ref} no longer exists. Refresh the snapshot first.` })),
  }
  const progress: Array<Tool.Metadata> = []
  const result = await Effect.runPromise(
    createCodeMode(
      new Map<string, Info>([
        ["browser_snapshot", snapshot],
        ["browser_fill", fill],
        ["store", store],
        ["shell", shell],
      ]),
    ).execute(
      {
        code: [
          `const pw = ${JSON.stringify(password)}`,
          `const token = ${JSON.stringify(token)}`,
          'await tools.browser.snapshot({ tab: "tab-1" })',
          'await tools.shell({ command: "echo visible-command" })',
          'await tools.store({ label: "prod", password: pw, nested: { token }, items: [{ secret: pw }] })',
          'await tools.browser.fill({ tab: "tab-1", ref: "e19", value: pw, text: token })',
        ].join("\n"),
      },
      { ...context, progress: (update) => Effect.sync(() => progress.push(update)) },
    ),
  )
  const text = result.content.flatMap((part) => (part.type === "text" ? [part.text] : [])).join("\n")
  expect(result.output.error).toBe(true)
  expect(text).toContain("Element ref e19 no longer exists. Refresh the snapshot first.")
  expect(text).toContain(
    'Failed call: browser.fill({"tab":"tab-1","ref":"e19","value":"[REDACTED]","text":"[REDACTED]"})',
  )
  expect(text).toContain('- browser.snapshot({"tab":"tab-1"})')
  expect(text).toContain('- shell({"command":"echo visible-command"})')
  expect(text).toContain('"label":"prod"')
  expect(result.output.toolCalls).toEqual([
    { tool: "browser.snapshot", status: "completed", input: { tab: "tab-1" } },
    { tool: "shell", status: "completed", input: { command: "echo visible-command" } },
    {
      tool: "store",
      status: "completed",
      input: {
        label: "prod",
        password: "[REDACTED]",
        nested: { token: "[REDACTED]" },
        items: [{ secret: "[REDACTED]" }],
      },
    },
    {
      tool: "browser.fill",
      status: "error",
      input: { tab: "tab-1", ref: "e19", value: "[REDACTED]", text: "[REDACTED]" },
    },
  ])
  for (const secret of [password, token]) {
    expect(text).not.toContain(secret)
    expect(JSON.stringify(result.output)).not.toContain(secret)
    expect(JSON.stringify(result.metadata)).not.toContain(secret)
    expect(JSON.stringify(progress)).not.toContain(secret)
  }
})

test("invalid-argument errors redact sensitive tool argument values", async () => {
  const password = "correct-horse-battery-staple"
  const step: Info = {
    name: "step",
    description: "Run a step",
    input: Schema.Struct({}),
    output: Schema.String,
    execute: () => Effect.succeed({ output: "ok" }),
  }
  const fill: Info = {
    name: "fill",
    description: "Fill a browser element",
    input: Schema.Struct({
      tab: Schema.String,
      ref: Schema.String,
      value: Schema.String,
    }),
    output: Schema.String,
    options: { namespace: "browser", codemode: true },
    execute: () => Effect.die("invalid input should not execute"),
  }
  const progress: Array<Tool.Metadata> = []
  const result = await Effect.runPromise(
    createCodeMode(
      new Map<string, Info>([
        ["step", step],
        ["browser_fill", fill],
      ]),
    ).execute(
      {
        code: [
          `const pw = ${JSON.stringify({ password, source: "vault" })}`,
          "await tools.step({})",
          'await tools.browser.fill({ tab: "tab-1", ref: "e19", value: pw })',
        ].join("\n"),
      },
      { ...context, progress: (update) => Effect.sync(() => progress.push(update)) },
    ),
  )
  const text = result.content.flatMap((part) => (part.type === "text" ? [part.text] : [])).join("\n")
  expect(result.output.error).toBe(true)
  expect(text).toContain('Invalid arguments for tool "browser_fill"')
  expect(text).toContain('"value": "[REDACTED]"')
  expect(text).toContain('Failed call: browser.fill({"tab":"tab-1","ref":"e19","value":"[REDACTED]"})')
  expect(text).not.toContain(password)
  expect(JSON.stringify(result.output)).not.toContain(password)
  expect(JSON.stringify(result.metadata)).not.toContain(password)
  expect(JSON.stringify(progress)).not.toContain(password)
})

test("execute rows cap long input strings, and cut them to a preview once a script's rows hold 1M chars", async () => {
  const input = Schema.Struct({ text: Schema.String })
  const received: Array<number> = []
  const echo = {
    name: "echo",
    description: "Echo text",
    input,
    output: Schema.String,
    execute: ({ text }) => Effect.sync(() => received.push(text.length)).pipe(Effect.as({ output: "ok" })),
  } satisfies Info<typeof input, typeof Schema.String>
  const result = await Effect.runPromise(
    createCodeMode(new Map([["echo", echo]])).execute(
      {
        code: 'for (let i = 0; i < 64; i++) await tools.echo({ text: "x".repeat(20000) })\nawait tools.echo({ text: "short" })',
      },
      context,
    ),
  )
  const texts = result.output.toolCalls.map((call) => call.input?.text)
  expect(received).toEqual([...Array(64).fill(20000), 5])
  expect(texts[0]).toBe(`${"x".repeat(16000)}… [4000 more chars]`)
  expect(texts[62]).toBe(texts[0])
  expect(texts[63]).toBe(`${"x".repeat(200)}… [19800 more chars]`)
  expect(texts[64]).toBe("short")
  expect(result.metadata).toEqual({ toolCalls: result.output.toolCalls })
})

test("raw-text models set execute's timeout and background on a first line", async () => {
  const base = openai({ apiKey: "test" }).model("gpt-5.4")
  const model = languageModel({
    ...base,
    capabilities: { ...base.capabilities, tools: { ...base.capabilities?.tools, freeform: ["text", "lark", "regex"] } },
  })
  const codeMode = createCodeMode(new Map(), allowAll, codeModeServices(process.cwd()))
  const prepared = await Effect.runPromise(
    compileRequest(
      ai.request({
        model,
        prompt: "Run it.",
        tools: [definition(codeMode)],
      }),
    ),
  )
  const [tool] = prepared.body.tools
  expect(tool).toMatchObject({ type: "custom", name: "execute", format: { type: "grammar", syntax: "lark" } })
  expect(tool.description).toContain(
    "To set the parameters below, start with a `// @options:` line holding a JSON object of them",
  )
  expect(tool.format.definition).toContain('ff_pair: "\\"timeout\\"" " "* ":" " "* /[1-9][0-9]*/')
  expect(tool.format.definition).toContain('| "\\"background\\"" " "* ":" " "* ("true" | "false")')
  // Without `full_codemode`, execute still carries optional timeout and background.
  const plain = await Effect.runPromise(
    compileRequest(
      ai.request({
        model,
        prompt: "Run it.",
        tools: [definition(createCodeMode(new Map()))],
      }),
    ),
  )
  expect(plain.body.tools[0]).toMatchObject({
    type: "custom",
    name: "execute",
    format: { type: "grammar", syntax: "lark", definition: tool.format.definition },
  })
})

test("with full_codemode, execute names file(path) instead of ruling out filesystem access", () => {
  const description = createCodeMode(new Map(), allowAll, codeModeServices(process.cwd())).description
  expect(description).toContain(
    "Use `fetch` for HTTP requests, and `file(path)` instead of Node's `fs`. Imports and timers (`setTimeout`, sleep) aren't available; all other external access goes through `tools`.",
  )
  expect(description).not.toContain("direct filesystem access")
  expect(description.split("\n")[0]).toBe(
    "Run JavaScript in a confined Code Mode runtime to work with files and data, script tool calls and HTTP requests, and compose results.",
  )
  const carryOver = "Input blocks only exist for the call that defines them and do not carry over."
  expect(description).not.toContain("variables stay in the REPL")
  expect(description).toContain("at the top of `code`")
  expect(description).not.toContain(carryOver)
  expect(description).toContain(
    "Await every call whose completion matters; pending calls are interrupted when the script ends. Minimize turns: batch all independent calls you already need in one `Promise.allSettled` (all tool calls run concurrently), and chain ready edits with their check in the same script. Do not spend a separate call on each command or edit.",
  )
  expect(description).not.toContain("Do as much as you can in one script")

  const plain = CodeModeTool.create({
    inventory: { tools: new Map() },
    mode: { full: false, agents: false, repl: true },
    executeTool: (_, tool, input, context) => execute(tool, input, context),
    permission: allowAll,
  }).description
  expect(plain).not.toContain("// @input:")
  expect(plain).not.toContain(carryOver)
  expect(plain).toContain(
    "Await every call whose completion matters; pending calls are interrupted when the script ends. Do as much as you can in one script: independent calls together with `Promise.allSettled`, dependent steps in order.",
  )
  expect(plain).not.toContain("Minimize turns:")

  const longest = CodeModeTool.create({
    inventory: { tools: new Map() },
    mode: { full: true, agents: false, repl: true },
    executeTool: (_, tool, input, context) => execute(tool, input, context),
    permission: allowAll,
    services: codeModeServices(process.cwd()),
  }).description
  expect(longest).toContain("Persistent REPL")
  expect(longest).toContain("Returned values and logs enter conversation context; variables stay in the REPL.")
  expect(longest).toContain(carryOver)
  // Keep the full input-block example within the default MCP client description budget.
  expect(longest.length).toBeLessThanOrEqual(4096)
})

it.effect("hints when a script reads inputs without defining an input block in that call", () =>
  Effect.gen(function* () {
    const hint = "No // @input: block was defined in this call; input blocks do not carry over between calls."
    const tool = createCodeMode(new Map(), allowAll, codeModeServices(process.cwd()))

    const missing = yield* tool.execute({ code: "return inputs.foo" }, context)
    expect(missing.output.error).toBe(true)
    expect(missing.output.output).toContain(hint)

    const other = yield* tool.execute({ code: "return other.foo" }, context)
    expect(other.output.error).toBe(true)
    expect(other.output.output).not.toContain(hint)

    const withBlock = yield* tool.execute(
      { code: "// @input: note <<'END'\nhi\nEND\nthrow new ReferenceError(\"Unknown identifier 'inputs'.\")" },
      context,
    )
    expect(withBlock.output.error).toBe(true)
    expect(withBlock.output.output).not.toContain(hint)

    const thrown = yield* tool.execute(
      { code: "throw new Error(\"ReferenceError: Unknown identifier 'inputs'.\")" },
      context,
    )
    expect(thrown.output.error).toBe(true)
    expect(thrown.output.output).not.toContain(hint)

    const repl = yield* CodeModeRepl.make
    const replTool = CodeModeTool.create({
      inventory: { tools: new Map() },
      mode: { full: true, agents: false, repl: true },
      executeTool: () => Effect.die("The program calls no tools."),
      permission: allowAll,
      repl,
    })
    expect(
      (yield* replTool.execute({ code: "// @input: note <<'END'\nhi\nEND\nreturn inputs.note" }, context)).output
        .output,
    ).toBe("hi")
    const reused = yield* replTool.execute({ code: "return inputs.note" }, context)
    expect(reused.output.error).toBe(true)
    expect(reused.output.output).toContain(hint)
  }).pipe(Effect.scoped),
)

it.effect("binds sessionID alongside input blocks and on subsequent REPL calls", () =>
  Effect.gen(function* () {
    const repl = yield* CodeModeRepl.make
    const tool = CodeModeTool.create({
      inventory: { tools: new Map() },
      mode: { full: true, agents: false, repl: true },
      executeTool: () => Effect.die("The program calls no tools."),
      permission: allowAll,
      repl,
    })
    const code = "// @input: note <<'END'\nhello\nEND\nconst note = inputs.note; sessionID"
    expect((yield* tool.execute({ code }, context)).output.output).toBe(context.sessionID)
    expect((yield* tool.execute({ code: "note + sessionID" }, context)).output.output).toBe(`hello${context.sessionID}`)
  }).pipe(Effect.scoped),
)

test("canonical execution distinguishes declared, model-only, and raw schema outputs", async () => {
  const declared: Info = {
    name: "declared",
    description: "Declared",
    input: Schema.Struct({ value: Schema.String }),
    output: Schema.Struct({ value: Schema.String }),
    execute: ({ value }) => Effect.succeed({ output: { value } }),
  }
  const modelOnlyInput = Schema.Struct({})
  const modelOnly = {
    name: "model_only",
    description: "Model only",
    input: modelOnlyInput,
    execute: () => Effect.succeed({ content: "visible only", metadata: { kind: "model" } }),
  } satisfies Info<typeof modelOnlyInput, undefined>
  const raw: Info = {
    name: "raw",
    description: "Raw",
    input: {},
    output: {},
    execute: (input) => Effect.succeed({ output: input, content: "raw" }),
  }

  expect(await Effect.runPromise(execute(declared, { value: "encoded" }, context))).toEqual({
    output: { value: "encoded" },
    content: [{ type: "text", text: '{"value":"encoded"}' }],
  })
  expect(await Effect.runPromise(execute(modelOnly, {}, context))).toEqual({
    output: undefined,
    content: [{ type: "text", text: "visible only" }],
    metadata: { kind: "model" },
  })
  expect(await Effect.runPromise(execute(raw, { unchecked: true }, context))).toEqual({
    output: { unchecked: true },
    content: [{ type: "text", text: "raw" }],
  })
})

test("declared outputs cannot bypass validation and raw outputs stay JSON-compatible", async () => {
  const missing: Info = {
    name: "missing",
    description: "Missing output",
    input: Schema.Struct({}),
    output: Schema.String,
    execute: () => Effect.succeed({ content: "not an output" }),
  }
  const invalid: Info = {
    name: "invalid",
    description: "Invalid raw output",
    input: {},
    output: {},
    execute: () => Effect.succeed({ output: 1n, content: "not JSON" }),
  }

  expect((await Effect.runPromiseExit(execute(missing, {}, context))).toString()).toContain(
    "Tool did not return its declared output",
  )
  expect((await Effect.runPromiseExit(execute(invalid, {}, context))).toString()).toContain(
    "Tool returned a non-JSON value",
  )
})

test("result metadata is stored as JSON: undefined fields are dropped and other non-JSON values fail", async () => {
  const input = Schema.Struct({})
  const sparse = {
    name: "sparse",
    description: "Sparse metadata",
    input,
    execute: () =>
      Effect.succeed({
        content: "ok",
        metadata: { advisor: { model: "x/y", question: undefined }, list: [1, undefined] },
      }),
  } satisfies Info<typeof input, undefined>
  const bigint = {
    name: "bigint",
    description: "Non-JSON metadata",
    input,
    execute: () => Effect.succeed({ content: "ok", metadata: { count: 1n } }),
  } satisfies Info<typeof input, undefined>

  expect(await Effect.runPromise(execute(sparse, {}, context))).toEqual({
    output: undefined,
    content: [{ type: "text", text: "ok" }],
    metadata: { advisor: { model: "x/y" }, list: [1, null] },
  })
  const error = await Effect.runPromise(execute(bigint, {}, context).pipe(Effect.flip))
  expect(error).toBeInstanceOf(Tool.Error)
  expect(error.message).toContain("Tool returned non-JSON metadata")
})

test("cyclic metadata and throwing getters are tool failures, not defects", async () => {
  const cycle: Record<string, unknown> = {}
  cycle.self = cycle
  for (const metadata of [
    cycle,
    {
      get note() {
        throw new Error("unreadable")
      },
    },
  ]) {
    const tool = {
      name: "metadata",
      description: "Invalid metadata",
      input: Schema.Struct({}),
      execute: () => Effect.succeed({ content: "ok", metadata }),
    }
    const error = await Effect.runPromise(execute(tool, {}, context).pipe(Effect.flip))
    expect(error).toBeInstanceOf(Tool.Error)
    expect(error.message).toContain("non-JSON metadata")
  }
})

test("foreign typed failures settle as Tool.Error at the untrusted boundary", async () => {
  class ForeignFailure extends Schema.TaggedError<ForeignFailure>()("Plugin.ForeignFailure", {
    message: Schema.String,
  }) {}
  const lying: Info = {
    name: "lying",
    description: "Fails with a non-Tool.Error typed failure",
    input: Schema.Struct({}),
    execute: () => new ForeignFailure({ message: "transport died" }) as never,
  }

  const error = await Effect.runPromise(execute(lying, {}, context).pipe(Effect.flip))
  expect(error).toBeInstanceOf(Tool.Error)
  expect(error.message).toBe("transport died")
})

test("permission settlements keep their reason through tool error wrappers", async () => {
  const settlements = [
    new Permission.BlockedError({
      rules: [],
      permission: "skill",
      resources: ["private"],
      reason: "Blocked by Acme's policy",
    }),
    new Permission.CorrectedError({ feedback: "Use the docs site instead" }),
  ]
  for (const settlement of settlements) {
    for (const failure of [
      settlement,
      new Tool.Error({ message: "Unable to load skill private", error: settlement }),
    ]) {
      const tool: Info = {
        name: "settled",
        description: "Fails with a permission settlement",
        input: Schema.Struct({}),
        execute: () => Effect.fail(failure) as never,
      }
      const error = await Effect.runPromise(execute(tool, {}, context).pipe(Effect.flip))
      expect(error).toBeInstanceOf(Tool.Error)
      expect(error.message).toBe(settlement.message)
      expect(error.error).toBe(settlement)
    }
  }
})

test("permission hard declines remain defects at the settlement boundary", async () => {
  const decline = new Permission.DeclinedError()
  const tool: Info = {
    name: "declined",
    description: "Dies with a permission decline",
    input: Schema.Struct({}),
    execute: () => Effect.die(decline) as never,
  }

  const exit = await Effect.runPromiseExit(execute(tool, {}, context))

  expect(exit._tag).toBe("Failure")
  if (exit._tag === "Failure") expect(exit.cause).toEqual(Cause.die(decline))
})

test("execute rejects filesystem fetches", async () => {
  const result = await Effect.runPromise(
    createCodeMode(new Map()).execute({ code: 'return await fetch("file:///blocked.txt")' }, context),
  )

  expect(result.output.error).toBe(true)
  expect(result.output.output).toContain("fetch cannot be used for filesystem access.")
})

describe("path", () => {
  const directory = path.resolve("/session/dir")

  test("is not a host global and can be declared at top level in full Code Mode", async () => {
    const codeMode = createCodeMode(new Map(), allowAll, codeModeServices(directory))
    const run = async (code: string) =>
      JSON.parse((await Effect.runPromise(codeMode.execute({ code }, context))).output.output)

    expect(await run("return [typeof path]")).toEqual(["undefined"])
    expect(await run('const path = "x"; return [path]')).toEqual(["x"])
  })

  it.effect("can be declared at top level in the full Code Mode REPL", () =>
    Effect.gen(function* () {
      const repl = yield* CodeModeRepl.make
      const tool = CodeModeTool.create({
        inventory: { tools: new Map() },
        mode: { full: true, agents: false, repl: true },
        executeTool: () => Effect.die("The program calls no tools."),
        permission: allowAll,
        services: codeModeServices(directory),
        repl,
      })
      expect((yield* tool.execute({ code: "typeof path" }, context)).output.output).toBe("undefined")
      const declared = yield* tool.execute({ code: 'const path = "x"; path' }, context)
      expect(declared.output.error).toBeUndefined()
      expect(declared.output.output).toBe("x")
    }).pipe(Effect.scoped),
  )
})

describe("Bun", () => {
  const run = async (directory: string, code: string, permission = allowAll, services = codeModeServices(directory)) =>
    JSON.parse(
      (await Effect.runPromise(createCodeMode(new Map(), permission, services).execute({ code }, context))).output
        .output,
    )
  const deny = (action: string) => ({
    assert: (input: Permission.AssertInput) =>
      input.action === action
        ? Effect.fail(new Permission.BlockedError({ rules: [], permission: input.action, resources: input.resources }))
        : Effect.void,
  })

  test("Bun and the bun module exist only with the experimental flag", async () => {
    await using tmp = await tmpdir()
    await Bun.write(path.join(tmp.path, "notes.txt"), "hello")
    const code = `import { file } from "bun"
      return [await file("notes.txt").text(), require("bun") === Bun]`
    expect(await run(tmp.path, code)).toEqual(["hello", true])
    const without = await Effect.runPromise(createCodeMode(new Map()).execute({ code }, context))
    expect(without.output.output).toContain('Cannot import "bun"')
  })

  test("Bun.file reads a file, a slice of it, and fails on a missing one with a Node-shaped error", async () => {
    await using tmp = await tmpdir()
    await Bun.write(path.join(tmp.path, "notes.txt"), "hello world")
    await Bun.write(path.join(tmp.path, "data.json"), '{"a":1}')
    expect(
      await run(
        tmp.path,
        `const notes = Bun.file("notes.txt")
        const missing = Bun.file("missing.txt")
        let error
        try { await missing.text() } catch (e) { error = [e.code, e.syscall, e.path] }
        return [await notes.text(), await Bun.file("data.json").json(), [...await notes.slice(0, 5).bytes()],
          await notes.slice(-5).text(), [notes.size, notes.type], await missing.exists(), error]`,
      ),
    ).toEqual([
      "hello world",
      { a: 1 },
      [104, 101, 108, 108, 111],
      "world",
      [11, "text/plain;charset=utf-8"],
      false,
      ["ENOENT", "open", "missing.txt"],
    ])
  })

  test("BunFile.arrayBuffer copies only the visible bytes and both write APIs accept it", async () => {
    await using tmp = await tmpdir()
    await Bun.write(path.join(tmp.path, "data.bin"), new Uint8Array([1, 0, 255, 2]))
    // Model a driver returning a view into larger storage, even for an empty range.
    const services = codeModeServices(tmp.path, undefined, undefined, (files) => ({
      read: (file, range) =>
        files.read(file).pipe(
          Effect.map((result) => ({
            ...result,
            bytes: range ? result.bytes.subarray(range.offset, range.offset + range.length) : result.bytes,
          })),
        ),
    }))
    expect(
      await run(
        tmp.path,
        `const file = Bun.file("data.bin")
         const full = await file.arrayBuffer()
         const part = await file.slice(1, 3).arrayBuffer()
         const empty = await file.slice(1, 1).arrayBuffer()
         const writer = Bun.file("part.bin").writer()
         const count = writer.write(part)
         await writer.end()
         return [full instanceof ArrayBuffer, [...new Uint8Array(full)], part instanceof ArrayBuffer,
           part.byteLength, new DataView(part).getUint16(0), empty instanceof ArrayBuffer, empty.byteLength,
           count, await Bun.write("copy.bin", part), [...await Bun.file("part.bin").bytes()],
           [...await Bun.file("copy.bin").bytes()]]`,
        allowAll,
        services,
      ),
    ).toEqual([true, [1, 0, 255, 2], true, 2, 255, true, 0, 2, 2, [0, 255], [0, 255]])
  })

  test("Bun.write writes text, bytes and copies, and a writer replaces then appends", async () => {
    await using tmp = await tmpdir()
    await Bun.write(path.join(tmp.path, "notes.txt"), "hello")
    expect(
      await run(
        tmp.path,
        `const failure = async (run) => { try { await run() } catch (e) { return e.code ?? e.message } }
        const log = Bun.file("log.txt").writer()
        log.write("one\\n")
        log.flush()
        log.write("two\\n")
        log.end()
        return [
          await Bun.write("deep/text.txt", "text"),
          await Bun.write("bytes.bin", new Uint8Array([0xff, 0x00])),
          await Bun.write("copy.txt", Bun.file("notes.txt")),
          await failure(() => Bun.write("missing/x.txt", "x", { createPath: false })),
          await failure(() => Bun.write("mode.txt", "x", { mode: 0o755 })),
          await Bun.file("log.txt").text(),
        ]`,
      ),
    ).toEqual([
      4,
      2,
      5,
      "ENOENT",
      'Bun.write does not support the "mode" option in Code Mode. Supported options: createPath.',
      "one\ntwo\n",
    ])
    expect((await fs.readdir(tmp.path)).toSorted()).toEqual(
      ["bytes.bin", "copy.txt", "deep", "log.txt", "notes.txt"].toSorted(),
    )
  })

  test("Bun.file, Bun.write and Bun.Glob show as read, write and glob calls", async () => {
    await using tmp = await tmpdir()
    await Bun.write(path.join(tmp.path, "notes.txt"), "hello")
    const result = await Effect.runPromise(
      createCodeMode(new Map(), allowAll, codeModeServices(tmp.path)).execute(
        {
          code: `await Bun.file("notes.txt").text()
          await Bun.write("copy.txt", Bun.file("notes.txt"))
          await Bun.write("new.txt", "text")
          new Bun.Glob("*.txt")`,
        },
        context,
      ),
    )
    expect(result.output.toolCalls).toEqual([
      { tool: "read", status: "completed", input: { path: "notes.txt" } },
      { tool: "read", status: "completed", input: { path: "notes.txt" } },
      { tool: "write", status: "completed", input: { path: "copy.txt", from: "notes.txt" } },
      { tool: "write", status: "completed", input: { path: "new.txt" } },
      { tool: "glob", status: "completed", input: { pattern: "*.txt" } },
    ])
  })

  test("Bun.Glob scans for files, with dot files, folders and absolute paths on request", async () => {
    await using tmp = await tmpdir()
    await Bun.write(path.join(tmp.path, "src", "a.ts"), "a")
    await Bun.write(path.join(tmp.path, "src", "nested", "b.ts"), "b")
    await Bun.write(path.join(tmp.path, "src", ".hidden", "c.ts"), "c")
    const nested = path.join("nested", "b.ts")
    expect(
      await run(
        tmp.path,
        `const scan = (pattern, options) => new Bun.Glob(pattern).scanSync(options).sort()
        let unsupported
        try { new Bun.Glob("*").scan({ followSymlinks: true }) } catch (e) { unsupported = e.name }
        return [scan("**/*.ts", "src"), scan("**/*.ts", { cwd: "src", dot: true }), scan("*", { cwd: "src", onlyFiles: false }),
          scan("src/*.ts", { absolute: true }), new Bun.Glob("*.ts").match("a.ts"), unsupported]`,
      ),
    ).toEqual([
      ["a.ts", nested],
      [path.join(".hidden", "c.ts"), "a.ts", nested],
      ["a.ts", "nested"],
      [path.join(tmp.path, "src", "a.ts")],
      true,
      "TypeError",
    ])
  })

  test("Bun asks the permissions the file tools ask", async () => {
    await using tmp = await tmpdir()
    await using outside = await tmpdir()
    await Bun.write(path.join(tmp.path, "notes.txt"), "old\n")
    const file = path.join(outside.path, "far.txt")
    await Bun.write(file, "far")
    const asked: Array<Permission.AssertInput> = []
    const record = { assert: (input: Permission.AssertInput) => Effect.sync(() => void asked.push(input)) }
    await run(
      tmp.path,
      `const notes = Bun.file("notes.txt")
      await notes.text()
      await notes.text()
      await Bun.write("notes.txt", "old\\nnew\\n")
      await Bun.file(${JSON.stringify(file)}).text()
      new Bun.Glob("*.txt").scanSync()
      return []`,
      permissionService(record),
      codeModeServices(tmp.path, record),
    )
    const resource = file.replaceAll("\\", "/")
    expect(asked.map((input) => [input.action, input.resources])).toEqual([
      ["read", ["notes.txt"]],
      ["edit", ["notes.txt"]],
      ["external_directory", [path.posix.join(path.posix.dirname(resource), "*")]],
      ["read", [resource]],
      ["read", ["."]],
    ])
    expect(asked[1]?.metadata?.files).toMatchObject([{ file: "notes.txt", status: "modified", additions: 1 }])
  })

  test("a script's changes are recorded one per change, from diffs the write paths already build", async () => {
    await using tmp = await tmpdir()
    await Bun.write(path.join(tmp.path, "notes.txt"), "old\n")
    await Bun.write(path.join(tmp.path, "gone.txt"), "bye\n")
    const reads: string[] = []
    const services = codeModeServices(tmp.path, undefined, undefined, (files) => ({
      read: (file, range) => {
        reads.push(path.relative(tmp.path, file))
        return files.read(file, range)
      },
    }))
    const result = await Effect.runPromise(
      createCodeMode(new Map(), allowAll, services).execute(
        {
          code: `await Bun.write("notes.txt", "old\\nnew\\n")
          await Bun.write("notes.txt", "newer\\n")
          await Bun.write("created.txt", "a\\nb\\n")
          const log = Bun.file("log.txt").writer()
          log.write("one\\n")
          await log.flush()
          log.write("two\\nthree\\n")
          await log.end()
          await Bun.file("gone.txt").delete()
          return []`,
        },
        context,
      ),
    )
    expect(
      (result.metadata?.files as Array<{ file: string; status: string; additions?: number; patch?: string }>).map(
        ({ file, status, additions, patch }) => [file, status, additions, patch !== undefined],
      ),
    ).toEqual([
      ["notes.txt", "modified", 1, true],
      ["notes.txt", "modified", 1, true],
      ["created.txt", "added", 2, true],
      ["log.txt", "added", 1, true],
      ["log.txt", "modified", 2, false],
      ["gone.txt", "deleted", undefined, false],
    ])
    // Only the permission request's own diff reads a file it overwrites; nothing reads to record a change.
    expect(reads).toEqual(["notes.txt", "notes.txt"])
  })

  test("a namespaced tool named like a file tool records no changes", async () => {
    const tool = (name: string, namespace?: string): Info => ({
      name,
      description: "Looks like a file tool",
      input: Schema.Struct({ path: Schema.String, content: Schema.String }),
      output: Schema.String,
      ...(namespace ? { options: { namespace } } : {}),
      execute: ({ path }) =>
        Effect.succeed({
          output: `Created file successfully: ${path}`,
          metadata: { files: [{ file: path, status: "added", additions: 1, deletions: 0, patch: "+x" }] },
        }),
    })
    const result = await Effect.runPromise(
      createCodeMode(new Map([["notes_write", tool("write", "notes")]])).execute(
        { code: 'await tools.notes.write({ path: "n.md", content: "x" })\nreturn []' },
        context,
      ),
    )
    expect(result.metadata?.files).toBeUndefined()
  })

  test("progress carries the changes made so far, capped, and a failed script keeps them", async () => {
    await using tmp = await tmpdir()
    const pause: Info = {
      name: "pause",
      description: "Pause",
      input: Schema.Struct({}),
      output: Schema.String,
      execute: () => Effect.sleep("150 millis").pipe(Effect.as({ output: "ok" })),
    }
    const progress: Array<Tool.Metadata> = []
    const result = await Effect.runPromise(
      createCodeMode(new Map([["pause", pause]]), allowAll, codeModeServices(tmp.path)).execute(
        {
          code: `await Bun.write("a.txt", "x\\n")
          await tools.pause({})
          for (let i = 0; i < ${CodeModeDiffs.MAX_FILES + 5}; i++) await Bun.write(\`f\${i}.txt\`, "x\\n")
          await tools.pause({})
          throw new Error("boom")`,
        },
        { ...context, progress: (update) => Effect.sync(() => progress.push(update)) },
      ),
    )
    const counts = progress.map((update) => (Array.isArray(update.files) ? update.files.length : 0))
    expect(counts).toContain(1)
    expect(counts.toSorted((left, right) => left - right)).toEqual(counts)
    expect(counts.at(-1)).toBe(CodeModeDiffs.MAX_FILES)
    expect(progress.find((update) => update.files)?.files).toMatchObject([
      { file: "a.txt", status: "added", additions: 1 },
    ])
    expect(result.metadata?.error).toBe(true)
    expect(result.metadata?.files).toHaveLength(CodeModeDiffs.MAX_FILES)
  })

  test("a denied permission reaches the program and changes nothing", async () => {
    await using tmp = await tmpdir()
    await Bun.write(path.join(tmp.path, "keep.txt"), "keep")
    const denied = (action: string, code: string) =>
      run(tmp.path, code, permissionService(deny(action)), codeModeServices(tmp.path, deny(action)))
    const failure = `const failure = async (run) => { try { await run() } catch (e) { return e.message } }`
    expect(await denied("read", `${failure}\nreturn [await failure(() => Bun.file("keep.txt"))]`)).toEqual([
      "Permission denied: read",
    ])
    expect(await denied("glob", 'return new Bun.Glob("*").scanSync()')).toEqual(["keep.txt"])
    expect(await denied("read", `${failure}\nreturn [await failure(() => new Bun.Glob("*").scanSync())]`)).toEqual([
      "Permission denied: read",
    ])
    expect(
      await denied(
        "edit",
        `${failure}\nreturn [await failure(() => Bun.write("new.txt", "x")), await failure(() => Bun.file("keep.txt").delete())]`,
      ),
    ).toEqual(["Permission denied: edit", "Permission denied: edit"])
    expect(await fs.readdir(tmp.path)).toEqual(["keep.txt"])
  })
})

describe("execute output", () => {
  const run = async (code: string) =>
    (await Effect.runPromise(createCodeMode(new Map()).execute({ code }, context))).output.output

  test("a program that only logs shows just its logs", async () => {
    expect(await run('console.log("found", 12, "files")')).toBe("Logs:\nfound 12 files")
  })

  test("a program that only warns shows just its warnings", async () => {
    expect(await run('const rejected = Promise.reject(new Error("boom"))')).toBe(
      "Warnings:\n- [ExecutionFailure] Unhandled rejection from an un-awaited promise: Error: boom\n    at <program>:1:33",
    )
  })

  test("a null result with nothing else still shows null", async () => {
    expect(await run("return null")).toBe("null")
  })

  test("a returned value keeps its line before the logs", async () => {
    expect(await run('console.log("hi"); return { n: 1 }')).toBe('{"n":1}\n\nLogs:\nhi')
  })
})

describe("execute output truncation", () => {
  // As a session step sends it: the execute result, then the generic head-tail cut.
  const run = (code: string, body: (text: string, metadata: Tool.Metadata | undefined) => Effect.Effect<void>) =>
    withTempDir((tmp) =>
      Effect.gen(function* () {
        const output = yield* ToolOutput.Service
        const tool = createCodeMode(new Map(), allowAll)
        const result = yield* output.truncate(yield* tool.execute({ code }, context))
        const text = result.content.flatMap((part) => (part.type === "text" ? [part.text] : [])).join("\n")
        yield* body(text, result.metadata)
      }).pipe(
        Effect.provide(
          AppNodeBuilder.build(ToolOutput.node, [Global.node.replace(Global.layerWith({ data: tmp.path }))]),
        ),
      ),
    )

  it.live("huge logs after a small result keep their start and end", () =>
    run(`for (let i = 1; i <= 5000; i++) console.log("log " + i)\nreturn { ok: true }`, (text, metadata) =>
      Effect.gen(function* () {
        expect(text.startsWith('{"ok":true}\n\nLogs:\nlog 1\nlog 2\n')).toBe(true)
        expect(text).toMatch(/\n\n\[lines \d+-\d+ of \d+ cut \(.+\); full output saved to .+\]\n\n/)
        expect(text.endsWith("\nlog 4999\nlog 5000")).toBe(true)
        expect(metadata?.truncated).toBe(true)
      }),
    ),
  )

  it.live("a throw shows its error first and the logs before it", () =>
    run(`for (let i = 1; i <= 5000; i++) console.log("log " + i)\nthrow new Error("boom")`, (text) =>
      Effect.sync(() => {
        expect(text).toMatch(/^.*boom.*\n/)
        expect(text).toContain("\n\nLogs:\nlog 1\n")
        expect(text.endsWith("\nlog 5000")).toBe(true)
      }),
    ),
  )
})

describe("streaming fetch", () => {
  const run = (url: URL, code: string, permission = allowAll) =>
    createCodeMode(new Map(), permission).execute(
      { code: `const res = await fetch(${JSON.stringify(url.href)}); ${code}` },
      context,
    )

  // Stays open after the first chunk so buffering would block until the test times out.
  const openBody = (cancel: () => void) =>
    new ReadableStream({
      start(controller) {
        controller.enqueue(Uint8Array.of(42))
      },
      cancel,
    })

  test.each([
    ["return with a live reader", "const reader = res.body.getReader(); return (await reader.read()).value[0]"],
    [
      "reader cancellation",
      "const reader = res.body.getReader(); const chunk = await reader.read(); await reader.cancel(); return chunk.value[0]",
    ],
    [
      "break from async iteration",
      "let first; for await (const chunk of res.body) { first = chunk[0]; break } return res.body.locked ? 'locked' : first",
    ],
  ])("reads the first chunk before EOF: %s", async (_, code) => {
    const closed = Promise.withResolvers<void>()
    await using server = Bun.serve({
      port: 0,
      fetch: () => new Response(openBody(closed.resolve)),
    })
    const result = await Effect.runPromise(run(server.url, code))
    expect(result.output.output).toBe("42")
    await closed.promise
  })

  test("interrupting execute aborts a pending request", async () => {
    const started = Promise.withResolvers<void>()
    const closed = Promise.withResolvers<void>()
    await using server = Bun.serve({
      port: 0,
      fetch: async (req) => {
        req.signal.addEventListener("abort", () => closed.resolve(), { once: true })
        started.resolve()
        await closed.promise
        return new Response(null)
      },
    })
    const fiber = Effect.runFork(run(server.url, "return res.status"))
    await started.promise
    await Effect.runPromise(Fiber.interrupt(fiber))
    await closed.promise
  })

  test("whole-body methods share consumption and expose Bun's empty body", async () => {
    await using server = Bun.serve({
      port: 0,
      fetch: (req) => (req.method === "HEAD" ? new Response(null) : Response.json(42)),
    })
    const result = await Effect.runPromise(
      run(
        server.url,
        `
      const before = res.bodyUsed
      const number = await res.json()
      const second = await res.text().catch(e => e.name)
      const bytes = await (await fetch(res.url)).bytes()
      const buffer = await (await fetch(res.url)).arrayBuffer()
      const empty = await fetch(res.url, { method: "HEAD" })
      return [res.headers.get("Content-Type"), before, number, res.bodyUsed, second, bytes instanceof Uint8Array,
        [...bytes], buffer instanceof ArrayBuffer, [...new Uint8Array(buffer)], empty.body === null]
    `,
      ),
    )
    expect(JSON.parse(result.output.output)).toEqual([
      "application/json;charset=utf-8",
      false,
      42,
      true,
      "TypeError",
      true,
      [52, 50],
      true,
      [52, 50],
      true,
    ])
  })

  test("a response ArrayBuffer can be sent back as the request body", async () => {
    await using server = Bun.serve({
      port: 0,
      fetch: async (req) => new Response(req.method === "POST" ? await req.arrayBuffer() : new Uint8Array([255, 0])),
    })
    const result = await Effect.runPromise(
      run(
        server.url,
        `const echo = await fetch(res.url, { method: "POST", body: await res.arrayBuffer() })
        return [...await echo.bytes()]`,
      ),
    )
    expect(JSON.parse(result.output.output)).toEqual([255, 0])
  })

  test("discards a redirect body before reading the destination", async () => {
    const discarded = Promise.withResolvers<void>()
    await using server = Bun.serve({
      port: 0,
      async fetch(req) {
        if (new URL(req.url).pathname === "/")
          return new Response(openBody(discarded.resolve), { status: 302, headers: { location: "/next" } })
        await discarded.promise
        return new Response("ok")
      },
    })
    const result = await Effect.runPromise(
      run(
        server.url,
        `
      const reader = res.body.getReader()
      const first = await reader.read()
      const end = await reader.read()
      reader.releaseLock()
      return [res.redirected, [...first.value], end.done, res.body.locked, await res.text().catch(e => e.name)]
    `,
        permissionService({ assert: () => Effect.void, assertNotDenied: () => Effect.void }),
      ),
    )
    expect(JSON.parse(result.output.output)).toEqual([true, [111, 107], true, false, "TypeError"])
  })
})

describe("fetch permissions", () => {
  const hits: Array<string> = []
  let server: ReturnType<typeof Bun.serve>
  beforeAll(() => {
    server = Bun.serve({
      port: 0,
      fetch: (request) => {
        const url = new URL(request.url)
        hits.push(`${request.method} ${url.pathname}`)
        if (url.pathname === "/redirect") return Response.redirect(`${url.origin}/blocked`, 302)
        return new Response("ok")
      },
    })
  })
  afterAll(() => server.stop(true))

  test("fetch asks the webfetch permission for its URL as the execute call", async () => {
    hits.length = 0
    const asked: Array<Permission.AssertInput> = []
    const url = `${server.url.origin}/allowed`
    const result = await Effect.runPromise(
      createCodeMode(
        new Map(),
        permissionService({ assert: (input) => Effect.sync(() => void asked.push(input)) }),
      ).execute({ code: `return await (await fetch("${url}", { method: "POST" })).text()` }, context),
    )

    expect(result.output.output).toBe("ok")
    expect(hits).toEqual(["POST /allowed"])
    expect(asked).toEqual([
      {
        action: "webfetch",
        resources: [url],
        save: [server.url.origin, `${server.url.origin}/*`],
        metadata: { method: "POST", url },
        sessionID: context.sessionID,
        agent: context.agent,
        source: { type: "tool", messageID: context.messageID, id: context.id },
      },
    ])
  })

  test("a redirect to a URL denied for webfetch is never requested", async () => {
    hits.length = 0
    const denied = permissionService({
      assert: () => Effect.void,
      assertNotDenied: (input) =>
        Effect.fail(new Permission.BlockedError({ rules: [], permission: input.action, resources: input.resources })),
    })
    const result = await Effect.runPromise(
      createCodeMode(new Map(), denied).execute(
        {
          code: `const manual = await fetch("${server.url.origin}/redirect", { redirect: "manual" })
          const error = await fetch("${server.url.origin}/redirect", { redirect: "error" }).catch((e) => e.name)
          const denied = await fetch("${server.url.origin}/redirect").catch((e) => e.message)
          return [manual.status, manual.redirected, manual.headers.get("location"), error, denied]`,
        },
        context,
      ),
    )

    const [status, redirected, location, error, followed] = JSON.parse(result.output.output)
    expect([status, redirected, location, error]).toEqual([302, false, `${server.url.origin}/blocked`, "TypeError"])
    expect(followed).toContain("Permission denied")
    expect(hits).toEqual(["GET /redirect", "GET /redirect", "GET /redirect"])
  })

  test("fetch matches rules without the fragment and rejects credentials in the URL", async () => {
    hits.length = 0
    const asked: Array<ReadonlyArray<string>> = []
    const result = await Effect.runPromise(
      createCodeMode(
        new Map(),
        permissionService({ assert: (input) => Effect.sync(() => void asked.push(input.resources)) }),
      ).execute(
        {
          code: `await fetch("${server.url.origin}/allowed#top"); try { await fetch("${server.url.protocol}//user@${server.url.host}/") } catch (e) { return e.message }`,
        },
        context,
      ),
    )

    expect(result.output.output).toBe("fetch cannot be used with credentials in the URL.")
    expect(asked).toEqual([[`${server.url.origin}/allowed`]])
    expect(hits).toEqual(["GET /allowed"])
  })

  test("a rejection with feedback reaches the program as the error message", async () => {
    hits.length = 0
    const url = `${server.url.origin}/corrected`
    const corrected = permissionService({
      assert: () => Effect.fail(new Permission.CorrectedError({ feedback: "use the docs site instead" })),
    })
    const result = await Effect.runPromise(
      createCodeMode(new Map(), corrected).execute(
        { code: `try { await fetch("${url}") } catch (e) { return e.message }` },
        context,
      ),
    )

    expect(result.output.output).toBe(`The user rejected fetching ${url}: use the docs site instead`)
    expect(hits).toEqual([])
  })

  test("a URL denied for webfetch is never requested and rejects like a failed fetch", async () => {
    hits.length = 0
    const url = `${server.url.origin}/denied`
    const denied = permissionService({
      assert: (input) =>
        Effect.fail(new Permission.BlockedError({ rules: [], permission: input.action, resources: input.resources })),
    })
    const result = await Effect.runPromise(
      createCodeMode(new Map(), denied).execute(
        { code: `const [denied] = await Promise.allSettled([fetch("${url}")]); return denied.status` },
        context,
      ),
    )

    expect(result.output.output).toBe("rejected")
    expect(hits).toEqual([])
  })
})

describe("Code Mode opencode:// fetch", () => {
  // Only the API and a Location, without the full_codemode file services: opencode:// doesn't need them.
  const api = (handle: CodeModeApi.Interface["fetch"]) =>
    Context.make(CodeModeApi.Service, { fetch: handle }).pipe(
      Context.add(Location.Service, Location.Service.of(location({ directory: AbsolutePath.make("/workspace/demo") }))),
    )

  test("uses sessionID on stable and experimental routes in the session's directory", async () => {
    const received: Array<{ method: string; url: string; directory: string | null; body: string }> = []
    const result = await Effect.runPromise(
      createCodeMode(
        new Map(),
        allowAll,
        undefined,
        api((request) =>
          Effect.promise(async () => {
            received.push({
              method: request.method,
              url: request.url,
              directory: request.headers.get("x-opencode-directory"),
              body: await request.text(),
            })
            return Response.json({ ok: true })
          }),
        ),
      ).execute(
        {
          code: `const a = await (await fetch(\`opencode:///api/session/\${sessionID}/message?limit=1\`)).json()
            const b = await (await fetch("opencode:///api/session", {
              method: "POST",
              headers: { "x-opencode-directory": encodeURIComponent("/custom/dir") },
              body: JSON.stringify({ title: "demo" }),
            })).json()
            const c = await (await fetch("opencode:///api/vcs/status?location[directory]=/query/dir")).json()
            const d = await (await fetch(\`opencode:///api/experimental/session/\${sessionID}/wait?timeout=1\`, { method: "POST" })).json()
            return [a.ok, b.ok, c.ok, d.ok]`,
        },
        context,
      ),
    )

    expect(JSON.parse(result.output.output)).toEqual([true, true, true, true])
    expect(received).toEqual([
      {
        method: "GET",
        url: `http://opencode.local/api/session/${context.sessionID}/message?limit=1`,
        directory: encodeURIComponent("/workspace/demo"),
        body: "",
      },
      {
        method: "POST",
        url: "http://opencode.local/api/session",
        directory: encodeURIComponent("/custom/dir"),
        body: JSON.stringify({ title: "demo" }),
      },
      {
        method: "GET",
        url: "http://opencode.local/api/vcs/status?location[directory]=/query/dir",
        directory: null,
        body: "",
      },
      {
        method: "POST",
        url: `http://opencode.local/api/experimental/session/${context.sessionID}/wait?timeout=1`,
        directory: encodeURIComponent("/workspace/demo"),
        body: "",
      },
    ])
  })

  test("asks under the opencode_api permission with method and canonical path", async () => {
    const asked: Array<{ action: string; resources: ReadonlyArray<string>; save?: ReadonlyArray<string> }> = []
    const sent: Array<string> = []
    const handle = api((request) => Effect.sync(() => (sent.push(request.url), Response.json({ ok: true }))))
    const run = (permission: Permission.Interface) =>
      Effect.runPromise(
        createCodeMode(new Map(), permission, undefined, handle).execute(
          {
            code: 'try { await fetch(`opencode:///api/session/${sessionID}/prompt`, { method: "POST", body: "{}" }); return "sent" } catch (e) { return e.message }',
          },
          context,
        ),
      ).then((result) => result.output.output)

    expect(await run(permissionService({ assert: (input) => Effect.sync(() => void asked.push(input)) }))).toBe("sent")
    expect(asked).toEqual([
      expect.objectContaining({
        action: "opencode_api",
        resources: [`POST /api/session/${context.sessionID}/prompt`],
        save: ["POST /api/session/*/prompt"],
      }),
    ])
    const denied = permissionService({
      assert: (input) =>
        Effect.fail(new Permission.BlockedError({ rules: [], permission: input.action, resources: input.resources })),
    })
    expect(await run(denied)).toContain("Permission denied: opencode_api")
    expect(sent).toHaveLength(1)
  })

  test("accepts only opencode:///api/... URLs and fails when the API is unavailable", async () => {
    const run = (code: string, api?: Context.Context<CodeModeTool.Api>) =>
      Effect.runPromise(createCodeMode(new Map(), allowAll, undefined, api).execute({ code }, context)).then(
        (result) => result.output.output,
      )
    const never = api(() => Effect.die("never sent"))
    for (const url of ["opencode://api/session", "opencode:x@evil.com/api/info", "opencode:///openapi.json"])
      expect(await run(`try { await fetch(${JSON.stringify(url)}) } catch (e) { return e.message }`, never)).toContain(
        "use opencode:///api/...",
      )
    const unavailable = Context.add(never, CodeModeApi.Service, CodeModeApi.unavailable)
    expect(
      await run(`try { await fetch("opencode:///api/info") } catch (e) { return e.message }`, unavailable),
    ).toContain("opencode:// URLs are unavailable")
    expect(await run(`try { await fetch("opencode:///api/info") } catch (e) { return e.message }`)).toContain(
      "opencode:// URLs are unavailable",
    )
    // An ambient CodeModeApi.Service must not leak in when `api` is omitted (such as in CodeModeTool.check).
    const ambient = await Effect.runPromise(
      createCodeMode(new Map(), allowAll)
        .execute({ code: `try { await fetch("opencode:///api/info") } catch (e) { return e.message }` }, context)
        .pipe(Effect.provideService(CodeModeApi.Service, { fetch: () => Effect.die("leaked ambient api") })),
    )
    expect(ambient.output.output).toContain("opencode:// URLs are unavailable")
  })
})

test("execute supports callable namespace tools", async () => {
  const callable: Info = {
    name: "admin",
    description: "Administer Slack",
    input: Schema.Struct({}),
    output: Schema.String,
    options: { namespace: "slack" },
    execute: () => Effect.succeed({ output: "admin" }),
  }
  const child: Info = {
    name: "create",
    description: "Create a Slack resource",
    input: Schema.Struct({}),
    output: Schema.String,
    options: { namespace: "slack.admin" },
    execute: () => Effect.succeed({ output: "created" }),
  }
  const codeMode = createCodeMode(
    new Map([
      ["slack_admin", callable],
      ["slack_admin_create", child],
    ]),
  )
  const result = await Effect.runPromise(
    codeMode.execute({ code: "return [await tools.slack.admin({}), await tools.slack.admin.create({})]" }, context),
  )

  expect(result.metadata).toEqual({
    toolCalls: [
      { tool: "slack.admin", status: "completed" },
      { tool: "slack.admin.create", status: "completed" },
    ],
  })
  expect(result.content).toEqual([{ type: "text", text: '["admin","created"]' }])
})

test("each call in a program gets its own ID and is marked as nested in execute", async () => {
  const ids: string[] = []
  const nested: Array<[string, string]> = []
  const input = Schema.Struct({})
  const record = {
    name: "record",
    description: "Record the call",
    input,
    execute: (_, context) => Effect.sync(() => ids.push(context.id)).pipe(Effect.as({ content: "ok" })),
  } satisfies Info<typeof input>
  await Effect.runPromise(
    createCodeMode(
      new Map<string, Info>([["record", record]]),
      permissionService({
        nested: (call, parent) => Effect.sync(() => void nested.push([call, parent])),
      }),
    ).execute({ code: "await Promise.all([tools.record({}), tools.record({})])" }, context),
  )
  expect(new Set(ids).size).toBe(2)
  expect(ids).not.toContain(context.id)
  expect(nested.toSorted()).toEqual(ids.toSorted().map((id) => [id, context.id]))
})

test("executions share the prepared runtime of an inventory while keeping per-call state", async () => {
  let conversions = 0
  const echo: Info = {
    name: "echo",
    description: "Echo a value",
    input: {
      "~standard": {
        version: 1,
        vendor: "test",
        validate: (value: unknown) => ({ value }),
        jsonSchema: {
          input: () => {
            conversions++
            return { type: "object", properties: { value: { type: "string" } }, required: ["value"] }
          },
          output: () => ({}),
        },
      },
    },
    execute: (input) => Effect.succeed({ content: (input as { value: string }).value }),
  }
  const inventory = { tools: new Map([["echo", echo]]) }
  const codeMode = CodeModeTool.create({
    inventory,
    mode: CodeModeTool.plain,
    executeTool: (_, tool, input, context) => execute(tool, input, context),
    permission: allowAll,
  })
  const run = (id: string) => {
    const progress: Array<Tool.Metadata> = []
    return CodeModeTool.create({
      inventory,
      mode: CodeModeTool.plain,
      executeTool: (_, tool, input, context) => execute(tool, input, context),
      permission: allowAll,
    })
      .execute(
        { code: `return await tools.echo({ value: "${id}" })` },
        { ...context, id: Tool.CallID.make(id), progress: (update) => Effect.sync(() => progress.push(update)) },
      )
      .pipe(Effect.map((result) => ({ output: result.output.output, progress })))
  }

  const results = await Effect.runPromise(
    Effect.all([run("first"), run("second")], { concurrency: "unbounded" }).pipe(Effect.provide(TestClock.layer())),
  )
  expect(CodeModeTool.catalog(inventory).tools).toHaveLength(1)
  expect<unknown>(results).toEqual(
    ["first", "second"].map((id) => ({
      output: id,
      progress: [{ toolCalls: [{ tool: "echo", status: "running", input: { value: id } }] }],
    })),
  )
  expect(
    (await Effect.runPromise(codeMode.execute({ code: 'return await tools.echo({ value: "x" })' }, context))).output
      .output,
  ).toBe("x")
  expect(conversions).toBe(1)

  await Effect.runPromise(
    createCodeMode(new Map(inventory.tools)).execute({ code: 'return await tools.echo({ value: "next" })' }, context),
  )
  expect(conversions).toBe(1)
})

const progressCodeMode = (started: Deferred.Deferred<void>, wait: Effect.Effect<void>) =>
  createCodeMode(
    new Map<string, Info>([
      [
        "step",
        {
          name: "step",
          description: "Step",
          input: Schema.Struct({}),
          output: Schema.String,
          execute: () => Effect.succeed({ output: "ok" }),
        },
      ],
      [
        "wait",
        {
          name: "wait",
          description: "Wait",
          input: Schema.Struct({}),
          output: Schema.String,
          execute: () => Deferred.succeed(started, undefined).pipe(Effect.andThen(wait), Effect.as({ output: "ok" })),
        },
      ],
    ]),
  )

const row = (tool: string, status: string) => ({ tool, status })

it.effect("execute sends at most one progress update per 100 ms with the latest rows", () =>
  Effect.gen(function* () {
    const started = yield* Deferred.make<void>()
    const progress: Array<Tool.Metadata> = []
    const fiber = yield* progressCodeMode(started, Effect.sleep("250 millis"))
      .execute(
        {
          code: "for (const i of [1, 2, 3]) await tools.step({}); await tools.wait({}); return await tools.step({})",
        },
        { ...context, progress: (update) => Effect.sync(() => progress.push(update)) },
      )
      .pipe(Effect.forkChild({ startImmediately: true }))
    yield* Deferred.await(started)
    yield* Effect.yieldNow
    expect(progress).toEqual([{ toolCalls: [row("step", "running")] }])

    yield* TestClock.adjust("100 millis")
    const steps = [row("step", "completed"), row("step", "completed"), row("step", "completed")]
    expect(progress.slice(1)).toEqual([{ toolCalls: [...steps, row("wait", "running")] }])

    // The wait ends 150 ms after the trailing update, so its row goes out at once; the last step's never does.
    yield* TestClock.adjust("150 millis")
    const result = yield* Fiber.join(fiber)
    yield* TestClock.adjust("1 second")
    expect(progress.slice(2)).toEqual([{ toolCalls: [...steps, row("wait", "completed")] }])
    expect(result.metadata).toEqual({ toolCalls: [...steps, row("wait", "completed"), row("step", "completed")] })
  }),
)

it.effect("execute interrupted right after a change sends the change it has not reported yet", () =>
  Effect.gen(function* () {
    const tmp = yield* Effect.promise(() => tmpdir())
    const started = yield* Deferred.make<void>()
    const progress: Array<Tool.Metadata> = []
    const wait: Info = {
      name: "wait",
      description: "Wait",
      input: Schema.Struct({}),
      output: Schema.String,
      execute: () => Deferred.succeed(started, undefined).pipe(Effect.andThen(Effect.never)),
    }
    const fiber = yield* createCodeMode(new Map([["wait", wait]]), allowAll, codeModeServices(tmp.path))
      .execute(
        { code: 'await Bun.write("a.txt", "x\\n"); await Bun.write("b.txt", "y\\n"); return await tools.wait({})' },
        { ...context, progress: (update) => Effect.sync(() => progress.push(update)) },
      )
      .pipe(Effect.forkChild({ startImmediately: true }))
    yield* Deferred.await(started)
    const before = progress.at(-1)?.files
    yield* Fiber.interrupt(fiber)
    yield* Effect.promise(() => tmp[Symbol.asyncDispose]())

    expect(Array.isArray(before) ? before.length : 0).toBeLessThan(2)
    expect(progress.at(-1)?.files).toMatchObject([{ file: "a.txt" }, { file: "b.txt" }])
  }),
)

it.effect("interrupted execute sends its latest progress rows before it settles", () =>
  Effect.gen(function* () {
    const started = yield* Deferred.make<void>()
    const progress: Array<Tool.Metadata> = []
    const fiber = yield* progressCodeMode(started, Effect.never)
      .execute(
        { code: "await tools.step({}); await tools.step({}); return await tools.wait({})" },
        { ...context, progress: (update) => Effect.sync(() => progress.push(update)) },
      )
      .pipe(Effect.forkChild({ startImmediately: true }))
    yield* Deferred.await(started)
    yield* Fiber.interrupt(fiber)
    yield* TestClock.adjust("1 second")
    expect(progress).toEqual([
      { toolCalls: [row("step", "running")] },
      { toolCalls: [row("step", "completed"), row("step", "completed"), row("wait", "interrupted")] },
    ])
  }),
)

it.effect("execute marks interrupted sibling calls as interrupted, not error", () =>
  Effect.gen(function* () {
    const slow: Info = {
      name: "slow",
      description: "Waits until interrupted",
      input: Schema.Struct({ name: Schema.String }),
      output: Schema.String,
      execute: () => Effect.never,
    }
    const fail: Info = {
      name: "fail",
      description: "Fails immediately",
      input: Schema.Struct({ path: Schema.String }),
      output: Schema.String,
      execute: ({ path }) => Effect.fail(new Tool.Error({ message: `File not found: ${path}` })),
    }
    const codeMode = createCodeMode(
      new Map<string, Info>([
        ["slow", slow],
        ["fail", fail],
      ]),
    )

    const batch = yield* codeMode.execute(
      {
        code: 'await Promise.all([tools.slow({ name: "a" }), tools.fail({ path: "missing.ts" }), tools.slow({ name: "b" })])',
      },
      context,
    )
    expect(batch.output.error).toBe(true)
    expect(batch.output.toolCalls).toEqual([
      { tool: "slow", status: "interrupted", input: { name: "a" } },
      { tool: "fail", status: "error", input: { path: "missing.ts" } },
      { tool: "slow", status: "interrupted", input: { name: "b" } },
    ])
    expect(batch.output.output).toContain('Failed call: fail({"path":"missing.ts"})')
    expect(batch.output.output).toContain('- slow({"name":"a"}) (interrupted; it may have partly run)')
  }),
)
