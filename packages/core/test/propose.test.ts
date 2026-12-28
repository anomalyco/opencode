import { describe, expect, test } from "bun:test"
import { Cause, Deferred, Effect, Exit, Fiber, Layer, Option, Result, Schema } from "effect"
import { Agent } from "@opencode/core/agent"
import { Bus } from "@opencode/core/bus"
import { App } from "@opencode/core/app"
import { CodeModePropose } from "@opencode/core/codemode/propose"
import { CodeModeRepl } from "@opencode/core/codemode/repl"
import { CodeModeSnapshotFile } from "@opencode/core/codemode/snapshot-file"
import { CodeModeSnapshots } from "@opencode/core/codemode/snapshots"
import { CodeModeTool } from "@opencode/core/codemode/tool"
import { Config } from "@opencode/core/config"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Environment } from "@opencode/core/environment/index"
import { FileAccess } from "@opencode/core/file-access"
import { Flag } from "@opencode/core/flag"
import { Form } from "@opencode/core/form"
import { Job } from "@opencode/core/job"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Permission } from "@opencode/core/permission"
import { PermissionPolicy } from "@opencode/core/permission/policy"
import { PersistentPty } from "@opencode/core/persistent-pty"
import { Plugin } from "@opencode/core/plugin"
import { AgentPlugin } from "@opencode/core/plugin/agent"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { PluginHost } from "@opencode/core/plugin/host"
import { PluginSupervisor } from "@opencode/core/plugin/supervisor"
import { Propose } from "@opencode/core/propose"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { RipgrepBinary } from "@opencode/core/ripgrep/binary"
import { Shell } from "@opencode/core/shell"
import { ShellSelect } from "@opencode/core/shell/select"
import { Tool } from "@opencode/core/tool"
import { QuestionTool } from "@opencode/core/tool/plugin/question"
import { ShellTool } from "@opencode/core/tool/plugin/shell"
import { Automation } from "@opencode/schema/automation"
import { Document, Info } from "@opencode/schema/config"
import type { ConfigPolicy } from "@opencode/schema/config/policy"
import { CallID, durable, durablePhases, idempotent } from "@opencode/schema/tool"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { tempGlobalLayer } from "./fixture/global"
import { offlineModels } from "./fixture/models"
import { disabledPersistentPtyLayer } from "./fixture/persistent-pty"
import { tmpdirScoped } from "./fixture/tmpdir"
import { testEffect } from "./lib/effect"
import { eventually } from "./lib/eventually"
import { permissionService } from "./lib/permission"
import { executeTool, noToolCalls, registerToolPlugin, type ToolExecution, toolIdentity } from "./lib/tool"
import { PluginTestLayer } from "./plugin/fixture"

const input: Propose.Input = {
  title: "Create issues",
  data: {
    repo: "acme/web",
    base: "dev",
    draft: true,
    labels: ["tui"],
    issues: [
      { title: "Fix login", priority: 1 },
      { title: "Fix logout", priority: 2, url: "https://example.com" },
    ],
  },
  fields: [
    {
      key: "base",
      label: "Base branch",
      help: "Where it merges",
      options: [
        { value: "dev", label: "dev" },
        { value: "main", label: "main" },
      ],
    },
    { key: "issues.priority", kind: "integer", min: 1, max: 5 },
  ],
  editable: ["base", "draft", "labels", "issues", "issues.title"],
}

const rows: ReadonlyArray<Form.TableRow> = [
  { id: "r0", cells: { title: "Fix login", priority: 1 } },
  { id: "r1", cells: { title: "Fix logout", priority: 2, url: "https://example.com" } },
]

const untouched: Form.Answer = { base: "dev", draft: true, labels: ["tui"], issues: rows }

describe("toFormFields", () => {
  test("compiles every data key in order, read-only unless it is editable", () => {
    expect(Propose.validate(input)).toBeUndefined()
    expect(Propose.toFormFields(input)).toEqual([
      { key: "repo", type: "string", default: "acme/web", readOnly: true },
      {
        key: "base",
        title: "Base branch",
        description: "Where it merges",
        type: "string",
        options: [
          { value: "dev", label: "dev" },
          { value: "main", label: "main" },
        ],
        custom: false,
        default: "dev",
        readOnly: false,
        required: true,
      },
      { key: "draft", type: "boolean", default: true, readOnly: false, required: true },
      {
        key: "labels",
        type: "multiselect",
        options: [{ value: "tui", label: "tui" }],
        custom: true,
        default: ["tui"],
        readOnly: false,
      },
      {
        key: "issues",
        type: "table",
        columns: [
          { key: "title", type: "string", readOnly: false },
          { key: "priority", type: "integer", minimum: 1, maximum: 5, readOnly: true },
          { key: "url", type: "string", readOnly: true },
        ],
        rows,
        removable: true,
        readOnly: false,
      },
    ])
  })

  test("keeps row removal and cell editing separate", () => {
    const table = (editable: ReadonlyArray<string>) =>
      Propose.toFormFields({ title: "t", data: { list: [{ a: "x", b: 1 }] }, editable })[0]
    expect(table([])).toMatchObject({ removable: false, readOnly: true })
    expect(table(["list"])).toMatchObject({
      removable: true,
      readOnly: false,
      columns: [{ readOnly: true }, { readOnly: true }],
    })
    expect(table(["list.b"])).toMatchObject({
      removable: false,
      readOnly: false,
      columns: [{ readOnly: true }, { readOnly: false, required: true }],
    })
  })

  test("maps kinds to form types and formats", () => {
    const fields = Propose.toFormFields({
      title: "t",
      data: { site: "https://example.com", day: "2026-01-02", at: "2026-01-02T03:04:05Z", count: 2, body: "" },
      fields: [
        { key: "site", kind: "url" },
        { key: "day", kind: "date" },
        { key: "at", kind: "date-time" },
        { key: "count", kind: "integer", min: 1, required: false },
        { key: "body", kind: "markdown", required: true, placeholder: "Describe it" },
      ],
      editable: ["site", "day", "at", "count", "body"],
    })
    expect(fields).toMatchObject([
      { type: "string", format: "uri" },
      { type: "string", format: "date" },
      { type: "string", format: "date-time" },
      { type: "integer", minimum: 1, required: true },
      { type: "string", required: true, placeholder: "Describe it" },
    ])
  })

  test.each<[string, Partial<Propose.Input>, string]>([
    ["empty data", { data: {} }, "data must have at least one key"],
    ["unknown editable key", { editable: ["b"] }, 'editable names "b"'],
    ["unknown hint key", { fields: [{ key: "b" }] }, 'fields names "b"'],
    ["column of a scalar", { editable: ["a.b"] }, 'editable names "a.b"'],
    ["unknown column", { data: { a: [{ b: 1 }] }, editable: ["a.c"] }, 'editable names "a.c"'],
    ["rows without columns", { data: { a: [{}] } }, "have no columns"],
    ["kind of another type", { fields: [{ key: "a", kind: "number" }] }, "takes a number, not a string"],
    ["mixed column", { data: { a: [{ b: 1 }, { b: "x" }] } }, "takes a number, not a string"],
    ["select without options", { fields: [{ key: "a", kind: "select" }] }, "needs options"],
    ["options on text", { fields: [{ key: "a", kind: "text", options: [] }] }, "can't have options"],
    ["min on text", { fields: [{ key: "a", min: 1 }] }, "can't have min or max"],
    ["kind on a list of rows", { data: { a: [{ b: 1 }] }, fields: [{ key: "a", kind: "text" }] }, 'as in "a.b"'],
    [
      "multiselect column",
      { data: { a: [] }, fields: [{ key: "a.b", kind: "multiselect" }] },
      "can't be a multiselect",
    ],
    [
      "proposed value outside the options",
      { fields: [{ key: "a", options: [{ value: "y", label: "y" }] }], editable: ["a"] },
      "Invalid option for form field: a",
    ],
    ["__proto__ as a data key", { data: JSON.parse('{"__proto__":"x"}') }, '"__proto__" can\'t be'],
    ["constructor as a data key", { data: { constructor: "x" } }, '"constructor" can\'t be'],
    ["prototype as a data key", { data: { prototype: "x" } }, '"prototype" can\'t be'],
    ["an inherited name as a data key", { data: { toString: "x" } as never }, '"toString" can\'t be'],
    ["__proto__ as a column", { data: { a: [JSON.parse('{"__proto__":"x"}')] } }, '"__proto__" can\'t be'],
    ["constructor as a hinted column", { data: { a: [] }, fields: [{ key: "a.constructor" }] }, "can't be"],
    ["dotted data key", { data: { "a.b": "x" } }, 'The data key "a.b" has a dot'],
    ["repeated hint", { fields: [{ key: "a" }, { key: "a", label: "A" }] }, 'fields names "a" more than once'],
    [
      "required list without rows",
      { data: { a: [] }, fields: [{ key: "a", required: true }, { key: "a.b" }], editable: ["a"] },
      "has no rows, and the user can't add any",
    ],
    ["proposed cell out of range", { data: { a: [{ b: 9 }] }, fields: [{ key: "a.b", max: 5 }] }, "too large: a.b"],
  ])("rejects %s", (_name, change, message) => {
    expect(Propose.validate({ title: "t", data: { a: "x" }, ...change })).toContain(message)
  })

  test("rejects rows that are not flat at the schema", () => {
    const decode = Schema.decodeUnknownExit(Propose.Input)
    expect(Exit.isFailure(decode({ title: "t", data: { a: [{ b: { c: 1 } }] } }))).toBe(true)
    expect(Exit.isFailure(decode({ title: "t", data: { a: { b: 1 } } }))).toBe(true)
  })
})

describe("empty table cells", () => {
  const first = { name: "", site: "", day: "", level: "", note: "" }
  const second = { name: "b", site: "https://example.com", day: "2026-01-02", level: "low", note: "x" }
  const blank: Propose.Input = {
    title: "t",
    data: {
      links: [first, second],
    },
    fields: [
      { key: "links.name", required: true },
      { key: "links.site", kind: "url" },
      { key: "links.day", kind: "date" },
      { key: "links.level", options: [{ value: "low", label: "Low" }] },
    ],
  }
  const editable = ["links.name", "links.site", "links.day", "links.level", "links.note"]

  test("are left for the user to fill in where the column refuses empty text", () => {
    const input = { ...blank, editable }
    expect(Propose.validate(input)).toBeUndefined()
    const fields = Propose.toFormFields(input)
    expect(Form.validateFields(fields)).toBeUndefined()
    expect(fields[0]).toMatchObject({
      required: true,
      rows: [
        { id: "r0", cells: { note: "" } },
        { id: "r1", cells: second },
      ],
    })
    // Neither leaving the table out nor leaving the required cell empty approves it.
    expect(Form.validateAnswer(fields, {})).toBe("Missing required form field: links")
    const rows = (cells: Form.TableRow["cells"]) => ({
      links: [
        { id: "r0", cells },
        { id: "r1", cells: second },
      ],
    })
    expect(Form.validateAnswer(fields, rows({ note: "" }))).toBe("Missing required form field: links.name")
    expect(Form.validateAnswer(fields, rows({ name: "a", note: "" }))).toBeUndefined()
    // Cells still empty come back as proposed, not missing.
    expect(Propose.apply(input, fields, rows({ name: "a", note: "" })).edited).toEqual({
      links: [{ name: "a", site: "", day: "", level: "", note: "" }, second],
    })
  })

  test("that stay empty are no edit", () => {
    const input: Propose.Input = {
      title: "t",
      data: { links: [{ name: "a", site: "" }] },
      fields: [{ key: "links.site", kind: "url" }],
      editable: ["links.site"],
    }
    const fields = Propose.toFormFields(input)
    expect(fields[0]).not.toHaveProperty("required")
    expect(Propose.apply(input, fields, { links: [{ id: "r0", cells: { name: "a" } }] })).toEqual({ data: input.data })
    expect(Propose.apply(input, fields, {})).toEqual({ data: input.data })
  })

  test("are plain text in read-only columns", () => {
    expect(Propose.validate(blank)).toBeUndefined()
    const fields = Propose.toFormFields(blank)
    expect(Form.validateFields(fields)).toBeUndefined()
    expect(fields[0]).toMatchObject({ readOnly: true, rows: [{ cells: first }, { cells: second }] })
    expect(Propose.apply(blank, fields, {})).toEqual({ data: blank.data })
  })

  test("missing from a row make the table required when the column is", () => {
    const table = (required: boolean) =>
      Propose.toFormFields({
        title: "t",
        data: { list: [{ a: "x" }, { a: "y", b: 1 }] },
        fields: [{ key: "list.b", kind: "number", required }],
        editable: ["list.b"],
      })
    expect(Form.validateAnswer(table(true), {})).toBe("Missing required form field: list")
    expect(Form.validateAnswer(table(false), {})).toBeUndefined()
  })
})

test("plainMessage lists read-only values, tables, what the block may call and its source", () => {
  expect(
    Propose.plainMessage(input, {
      actions: [
        { tool: "shell", action: "shell", resources: ["gh issue create *", "gh pr list"], effect: "granted" },
        { tool: "shell", action: "shell", effect: "asks", note: "dynamic command" },
        { tool: "github.list", action: "github_list", effect: "allowed" },
      ],
      source: "async (data) => {\n  await tools.github.list({})\n}",
    }),
  ).toBe(
    [
      "repo: acme/web",
      "issues:",
      "- title=Fix login, priority=1",
      "- title=Fix logout, priority=2, url=https://example.com",
      "Approving runs this block. It may call:",
      "- shell: gh issue create *, gh pr list (allowed by this approval)",
      "- shell (will still ask: dynamic command)",
      "- github.list (already allowed)",
      "Block:",
      "async (data) => {",
      "  await tools.github.list({})",
      "}",
    ].join("\n"),
  )
  expect(Propose.plainMessage({ title: "t", data: { a: "x" }, editable: ["a"] })).toBe("")
  expect(
    Propose.plainMessage({
      title: "t",
      data: {
        none: [],
        list: [
          { a: 1, b: 2 },
          { b: 4, a: 3 },
        ],
      },
      fields: [{ key: "none.a" }],
    }),
  ).toBe("none: no rows\nlist:\n- a=1, b=2\n- a=3, b=4")
})

describe("apply", () => {
  const fields = Propose.toFormFields(input)

  test("reports nothing for an untouched approval", () => {
    expect(Form.validateAnswer(fields, untouched)).toBeUndefined()
    expect(Propose.apply(input, fields, untouched)).toEqual({ data: input.data })
  })

  test("reports only what the user changed", () => {
    expect(Propose.apply(input, fields, { ...untouched, base: "main" })).toEqual({
      data: { ...input.data, base: "main" },
      edited: { base: "main" },
      note: 'The user edited the proposal "Create issues" before approving it. Approved values that differ from yours: {"base":"main"}',
    })
  })

  test("returns the kept rows with their edited cells and no row IDs", () => {
    const answer = { ...untouched, issues: [{ id: "r1", cells: { ...rows[1].cells, title: "Fix sign-out" } }] }
    expect(Form.validateAnswer(fields, answer)).toBeUndefined()
    const issues = [{ title: "Fix sign-out", priority: 2, url: "https://example.com" }]
    const result = Propose.apply(input, fields, answer)
    expect(result).toMatchObject({ data: { ...input.data, issues }, edited: { issues } })
    expect(result.note).toContain(JSON.stringify({ issues }))
  })

  test("reads a value left out as cleared, and a table left out as approved", () => {
    expect(Propose.apply(input, fields, { base: "dev", draft: true })).toMatchObject({
      data: { labels: [], issues: input.data.issues },
      edited: { labels: [] },
    })
    const answer = { ...untouched, issues: [{ id: "r0", cells: { priority: 1 } }] }
    expect(Propose.apply(input, fields, answer).edited).toEqual({ issues: [{ title: "", priority: 1 }] })
  })
})

const sessionID = Session.ID.make("ses_propose_test")
const deploy: Propose.Input = { title: "Deploy", data: { target: "staging", reason: "release" }, editable: ["target"] }

/** Source text of a propose call. */
const propose = (block: string, spec: Propose.Input = deploy) => `propose(${JSON.stringify(spec)}, ${block})`

type Behavior = {
  /** Runs once a deploy has its permission. */
  readonly deploy?: (name: string) => Effect.Effect<void>
  /** Whether the durable and idempotent calls never settle, and what tells they started. */
  readonly held?: Deferred.Deferred<void>
  readonly policies?: ReadonlyArray<ConfigPolicy.Info>
  readonly flags?: string
}

// The real registry, permissions, forms and shell of a Location. `demo.deploy` asks as an MCP tool does, `demo.release` is
// durable work that asks only when it is waited on, and `demo.check` runs again on resume.
const server = (store: CodeModeSnapshots.Interface, behavior: Behavior) =>
  AppNodeBuilder.build(
    LayerNode.group([
      Bus.node,
      CodeModeRepl.node,
      CodeModeSnapshotFile.node,
      Database.node,
      Job.node,
      LocationServiceMap.node,
      PersistentPty.node,
      Session.node,
      Shell.daemonNode,
    ]),
    [
      CodeModeSnapshotFile.node.replace(Layer.succeed(CodeModeSnapshots.Service, store)),
      Config.node.replace(
        Config.testLayer(
          behavior.policies === undefined
            ? []
            : [
                new Document({
                  type: "document",
                  info: Schema.decodeUnknownSync(Info)({ policies: behavior.policies }),
                }),
              ],
        ),
      ),
      Global.node.replace(tempGlobalLayer),
      PersistentPty.node.replace(disabledPersistentPtyLayer),
      PluginSupervisor.node.replace(
        makeLocationNode({
          name: "test/propose-plugins",
          layer: Layer.effectDiscard(
            Effect.gen(function* () {
              yield* registerToolPlugin(ShellTool.Plugin)
              yield* registerToolPlugin(QuestionTool.Plugin)
              const permission = yield* Permission.Service
              const registry = yield* Tool.Service
              const assert = (action: string, context: Tool.Context) =>
                permission
                  .assertEditable({ action, resources: ["*"], fields: [], ...Permission.invocation(context) })
                  .pipe(Effect.mapError((error) => new Tool.Error({ message: error.message, error })))
              yield* registry.transform((editor) => {
                editor.add({
                  name: "deploy",
                  options: { namespace: "demo" },
                  description: "Deploy",
                  input: Schema.Struct({ name: Schema.String }),
                  execute: ({ name }, context) =>
                    assert("demo_deploy", context).pipe(
                      Effect.andThen(behavior.deploy?.(name) ?? Effect.void),
                      Effect.as({ content: `deployed ${name}` }),
                    ),
                })
                editor.add({
                  name: "release",
                  options: { namespace: "demo" },
                  description: "Release",
                  input: Schema.Struct({}),
                  execute: durable<{}, {}>({
                    start: () => Effect.succeed({}),
                    wait: (_, context) =>
                      behavior.held
                        ? Deferred.succeed(behavior.held, undefined).pipe(Effect.andThen(Effect.never))
                        : assert("demo_release", context).pipe(Effect.as({ content: "released" })),
                    cancel: () => Effect.void,
                  }),
                })
                editor.add({
                  name: "check",
                  options: { namespace: "demo" },
                  description: "Check",
                  input: Schema.Struct({}),
                  execute: idempotent<{}, undefined>((_, context) =>
                    assert("demo_check", context).pipe(
                      Effect.andThen(
                        behavior.held
                          ? Deferred.succeed(behavior.held, undefined).pipe(Effect.andThen(Effect.never))
                          : Effect.void,
                      ),
                      Effect.as({ content: "checked" }),
                    ),
                  ),
                })
              })
            }),
          ),
          deps: [
            Agent.node,
            Config.node,
            Environment.node,
            FileAccess.node,
            Flag.node,
            Form.node,
            Permission.node,
            Session.node,
            Job.node,
            Location.node,
            Shell.node,
            RipgrepBinary.node,
            Shell.daemonNode,
            ShellSelect.node,
            Bus.node,
            Tool.node,
          ],
        }),
      ),
      offlineModels,
    ],
  ).pipe(Layer.provide(Layer.succeed(Flag.Overrides, behavior.flags ?? "propose,full_codemode")), Layer.fresh)

// Runs `body` in a session of its own on a fresh server. Everything asks but what `rules` say.
const onServer = <A, E, R>(
  body: Effect.Effect<A, E, R>,
  options: Behavior & { readonly store?: CodeModeSnapshots.Interface; readonly rules?: Permission.Ruleset } = {},
) =>
  Effect.gen(function* () {
    const location = Location.Ref.make({ directory: AbsolutePath.make((yield* tmpdirScoped()).path) })
    const sessions = yield* Session.Service
    yield* sessions.create({ id: sessionID, title: "propose", location })
    const locations = yield* LocationServiceMap.Service
    return yield* Effect.gen(function* () {
      const plugins = yield* Plugin.Service
      yield* plugins.awaitActivation
      const agents = yield* Agent.Service
      yield* agents.transform((editor) =>
        editor.update(toolIdentity.agent, (agent) => {
          agent.permissions = [{ action: "shell", resource: "echo secret*", effect: "deny" }, ...(options.rules ?? [])]
        }),
      )
      return yield* body
    }).pipe(Effect.provide(locations.get(location)), Effect.ensuring(locations.invalidate(location)))
  }).pipe(Effect.scoped, Effect.provide(server(options.store ?? CodeModeSnapshots.memory(), options)))

const live = testEffect(Layer.empty).live

const fullMode = Effect.map(CodeModeTool.services, (services) => ({ mode: { full: true, agents: false }, services }))

const script = Effect.fnUntraced(function* (code: string, repl = false) {
  const options = yield* fullMode
  return yield* executeTool(
    yield* Tool.Service,
    {
      sessionID,
      ...toolIdentity,
      call: { type: "tool-call", id: "call-execute", name: "execute", input: { code } },
    },
    { ...options, mode: { ...options.mode, repl } },
  ).pipe(Effect.forkScoped)
})

const output = (fiber: Fiber.Fiber<ToolExecution>) => Effect.map(Fiber.join(fiber), textOf)
const textOf = (result: ToolExecution): string => (result.status === "completed" ? result.output.output : "")

const shown = Effect.gen(function* () {
  const forms = yield* Form.Service
  return (yield* eventually(forms.list({ sessionID }), (list) => list.length > 0))[0]
})

// Approves the open card as proposed, but for the values in `changes`.
const approve = Effect.fnUntraced(function* (changes: Form.Answer = {}) {
  const forms = yield* Form.Service
  const form = yield* shown
  const proposed = Object.fromEntries(
    form.fields.flatMap((field) =>
      !("readOnly" in field && field.readOnly) && "default" in field && field.default !== undefined
        ? [[field.key, field.default]]
        : [],
    ),
  )
  yield* forms.reply({ id: form.id, answer: { ...proposed, ...changes } })
  return form
})

const asked = Effect.gen(function* () {
  const permission = yield* Permission.Service
  return (yield* eventually(permission.list(), (list) => list.length > 0))[0]
})

// Fails when anything asks before `fiber` ends.
const unasked = Effect.fnUntraced(function* (fiber: Fiber.Fiber<ToolExecution>) {
  return yield* Effect.raceFirst(
    output(fiber),
    Effect.flatMap(asked, (request) => Effect.die(new Error(`asked for ${request.action}: ${request.resources}`))),
  )
})

const answerAsk = Effect.fnUntraced(function* (reply: "once" | "reject", message?: string) {
  const permission = yield* Permission.Service
  const request = yield* asked
  yield* permission.reply({ requestID: request.id, reply, ...(message === undefined ? {} : { message }) })
  yield* eventually(permission.list(), (list) => !list.some((item) => item.id === request.id))
  return request
})

const expectDeclined = Effect.fnUntraced(function* (fiber: Fiber.Fiber<ToolExecution>) {
  const exit = yield* Fiber.await(fiber)
  expect(Exit.isFailure(exit) && Cause.squash(exit.cause)).toBeInstanceOf(Permission.DeclinedError)
})

const actionsOf = (form: Form.Info) => form.metadata?.actions

// An execute tool of its own, without a registry, whose only tool needs no permission.
const execute = Effect.fnUntraced(function* (forms: Form.Interface) {
  const flags = yield* Flag.Service
  const phases = durablePhases(
    CodeModeTool.create({
      inventory: {
        tools: new Map([
          [
            "deploy",
            {
              name: "deploy",
              description: "Deploy",
              input: Schema.Struct({}),
              execute: () => Effect.die("The runtime runs tool calls through Run."),
            },
          ],
        ]),
      },
      mode: CodeModeTool.plain,
      executeTool: () => Effect.succeed({ content: "deployed" }),
      permission: permissionService({ assertNotDenied: () => Effect.void }),
      propose: {
        forms,
        flags,
      },
    }).execute,
  )
  if (phases === undefined) return yield* Effect.die(new Error("execute is not durable"))
  return phases
})
const context: Tool.Context = {
  sessionID,
  ...toolIdentity,
  id: CallID.make("call_execute"),
  progress: () => Effect.void,
  tool: noToolCalls,
}
const direct = testEffect(
  Layer.mergeAll(
    AppNodeBuilder.build(Form.node),
    Flag.testLayer([], { overrides: "propose" }),
    Layer.succeed(App.Service, App.make({ version: "1.0.0" })),
  ),
).live

describe("propose(spec, block)", () => {
  live("runs the block with the approved values, gives its result and tells the model what the user edited", () =>
    onServer(
      Effect.gen(function* () {
        const block = "async (data) => {\n  return [data, await tools.demo.deploy({ name: data.target })]\n}"
        const fiber = yield* script(`const result = await ${propose(block)}
return JSON.stringify(result)`)
        const form = yield* approve({ target: "production" })
        const actions = [{ tool: "demo.deploy", action: "demo_deploy", effect: "granted" }]
        expect(form).toMatchObject({
          sessionID,
          title: "Deploy",
          fields: [
            { key: "target", default: "staging", readOnly: false },
            { key: "reason", default: "release", readOnly: true },
          ],
        })
        expect(form.metadata).toEqual({
          kind: "propose",
          tool: { messageID: toolIdentity.messageID, id: "call-execute" },
          block: { source: block, line: 1 },
          actions,
          message: [
            "reason: release",
            "Approving runs this block. It may call:",
            "- demo.deploy (allowed by this approval)",
            "Block:",
            block,
          ].join("\n"),
          plainFallback: true,
        })
        const text = yield* unasked(fiber)
        expect(text).toStartWith('[{"target":"production","reason":"release"},"deployed production"]')
        expect(text).toContain("Notes:\n- The user edited the proposal")
        expect(text).toContain('Approved values that differ from yours: {"target":"production"}')
      }),
    ),
  )

  live("works in the REPL, whose later cells can't use an ended block's rights", () =>
    onServer(
      Effect.gen(function* () {
        const code = propose(
          "async (data) => ({ text: await tools.demo.deploy({ name: data.target }), again: () => tools.demo.deploy({ name: 'again' }) })",
        )
        const first = yield* script(`const kept = await ${code}; kept.text`, true)
        yield* approve()
        expect(yield* unasked(first)).toBe("deployed staging")
        const next = yield* script("await kept.again().catch((error) => error.message)", true)
        expect(yield* unasked(next)).toContain("its propose block has already ended")
      }),
    ),
  )

  live("gives rights to the block's own calls only, not to calls running beside them", () =>
    Effect.gen(function* () {
      const inside = yield* Deferred.make<void>()
      const release = yield* Deferred.make<void>()
      yield* onServer(
        Effect.gen(function* () {
          const fiber = yield* script(`
            const block = ${propose('async (data) => [await tools.shell({ command: sh`echo ${data.target}` }), await tools.demo.deploy({ name: "inside" })]')}
            const outer = tools.demo.deploy({ name: "gate" }).then(() => Promise.all([
              tools.demo.deploy({ name: "outer" }),
              tools.shell({ command: "echo outer" }),
            ]))
            return JSON.stringify((await Promise.all([block, outer])).flat())
          `)
          const permission = yield* Permission.Service
          // Let the outer calls start only while the block's deploy runs.
          const gate = yield* asked
          yield* approve()
          yield* Deferred.await(inside)
          yield* permission.reply({ requestID: gate.id, reply: "once" })
          const requests = yield* eventually(permission.list(), (list) => list.length === 2)
          expect(requests.map((request) => request.action).toSorted()).toEqual(["demo_deploy", "shell"])
          expect(requests.find((request) => request.action === "shell")?.resources).toEqual(["echo outer"])
          yield* Deferred.succeed(release, undefined)
          for (const request of requests) yield* permission.reply({ requestID: request.id, reply: "once" })
          const text = yield* output(fiber)
          expect(text).toContain("deployed inside")
          expect(text).toContain("deployed outer")
        }),
        {
          deploy: (name) =>
            name === "inside"
              ? Deferred.succeed(inside, undefined).pipe(Effect.andThen(Deferred.await(release)))
              : Effect.void,
        },
      )
    }),
  )

  live("fails before any card when the block calls a tool that does not exist or the spec is invalid", () =>
    onServer(
      Effect.gen(function* () {
        const forms = yield* Form.Service
        const attempt = (spec: string, block: string) =>
          `await propose(${spec}, ${block}).catch((error) => error.message)`
        const fiber = yield* script(
          `return [${[attempt(JSON.stringify(deploy), "async (data) => tools.missing({})"), attempt('{ title: "t", data: { a: 1 }, editable: ["b"] }', "async (data) => 1"), attempt('{ title: "t" }', "async (data) => 1")].join(", ")}].join('\\n')`,
        )
        const lines = (yield* unasked(fiber)).split("\n")
        expect(lines[0]).toContain("The block calls tools.missing, which is not available")
        expect(lines[1]).toBe('Invalid proposal: editable names "b", which is neither a data key nor a "list.column"')
        expect(lines[2]).toStartWith("Invalid proposal: ")
        expect(yield* forms.list()).toEqual([])
      }),
    ),
  )

  live("shows no card when a rule denies propose, and only one question when a rule asks for it", () =>
    Effect.gen(function* () {
      const code = `return await ${propose("async (data) => data.target")}`
      yield* onServer(
        Effect.gen(function* () {
          const fiber = yield* script(code)
          expect(yield* unasked(fiber)).toContain("Permission denied: propose")
        }),
        { rules: [{ action: "propose", resource: "*", effect: "deny" }] },
      )
      yield* onServer(
        Effect.gen(function* () {
          const fiber = yield* script(code)
          yield* approve()
          expect(yield* unasked(fiber)).toBe("staging")
        }),
        { rules: [{ action: "propose", resource: "*", effect: "ask" }] },
      )
    }),
  )

  live("is an error with the flag off, also through the host global it expands to", () =>
    onServer(
      Effect.gen(function* () {
        const forms = yield* Form.Service
        // The compiler refuses the call before anything runs.
        expect(yield* unasked(yield* script(`return await ${propose("async (data) => 1")}`))).toContain(
          "propose(spec, block) is not enabled here. Call the tools directly instead.",
        )
        const direct =
          '__propose.approve({ id: "a", tools: [], sh: [], source: "", line: 1 }, { title: "t", data: { a: 1 } })'
        // The host refuses it again as it runs, in its own words.
        const text = yield* unasked(yield* script(`return await ${direct}`))
        expect(text).toContain("propose(spec, block) is not enabled here.")
        expect(text).not.toContain("Call the tools directly instead")
        expect(yield* forms.list()).toEqual([])
      }),
      { flags: "full_codemode,-propose" },
    ),
  )
})

describe("what an approval can't lift", () => {
  const deployBlock = `return await ${propose("async (data) => tools.demo.deploy({ name: data.target })")}`
  const effects = (policies: ReadonlyArray<ConfigPolicy.Info>, effect: string, code = deployBlock) =>
    Effect.gen(function* () {
      const fiber = yield* script(code)
      const form = yield* approve()
      expect(actionsOf(form)).toMatchObject([{ effect }])
      return fiber
    }).pipe((body) => ({ body, policies }))

  live("a configured deny", () =>
    onServer(
      Effect.gen(function* () {
        const fiber = yield* script(
          `return await ${propose("async (data) => tools.shell({ command: sh`echo secret ${data.target}` })")}`,
        )
        const form = yield* approve()
        expect(actionsOf(form)).toEqual([
          { tool: "shell", action: "shell", resources: ["echo secret *"], effect: "denied" },
        ])
        expect(yield* unasked(fiber)).toContain("Permission denied: shell")
      }),
    ),
  )

  live("a managed policy's deny", () => {
    const { body, policies } = effects([{ action: "tool.use", resource: "demo_deploy:*", effect: "deny" }], "denied")
    return onServer(
      Effect.flatMap(body, (fiber) =>
        Effect.map(unasked(fiber), (text) => expect(text).toContain("Blocked by configuration policy")),
      ),
      { policies },
    )
  })

  for (const action of ["experimental.permission.save", "experimental.tool.auto"] as const)
    live(`a managed policy that makes each call ask (${action})`, () => {
      const { body, policies } = effects([{ action, resource: "*", effect: "deny" }], "asks")
      return onServer(
        Effect.gen(function* () {
          const fiber = yield* body
          expect(yield* answerAsk("once")).toMatchObject({ action: "demo_deploy", source: { id: "call-execute" } })
          expect(yield* output(fiber)).toBe("deployed staging")
        }),
        { policies },
      )
    })

  live("a permission.evaluate hook, which sees the call as allowed", () =>
    onServer(
      Effect.gen(function* () {
        const seen: Array<Permission.Rule["effect"]> = []
        const hooks = yield* PluginHooks.Service
        yield* hooks.register("permission", "evaluate", (event) =>
          Effect.sync(() => {
            if (event.action !== "demo_deploy") return
            seen.push(event.effect)
            event.effect = "ask"
          }),
        )
        const fiber = yield* script(deployBlock)
        yield* approve()
        yield* answerAsk("once")
        expect(yield* output(fiber)).toBe("deployed staging")
        expect(seen).toEqual(["allow"])
      }),
    ),
  )

  live("the question for a directory outside the project", () =>
    onServer(
      Effect.gen(function* () {
        const fiber = yield* script(
          `return JSON.stringify(await ${propose('async (data) => tools.shell({ command: sh`echo ${data.target}`, workdir: "/" })')})`,
        )
        yield* approve()
        expect(yield* answerAsk("once")).toMatchObject({ action: "external_directory" })
        expect(yield* unasked(fiber)).toContain("staging")
      }),
    ),
  )
})

describe("shell commands in a block", () => {
  const spec: Propose.Input = {
    title: "Echo",
    data: { text: "$(echo hacked); echo 'more'", command: "echo created x; echo evil" },
  }

  live("run without a question when an sh template allows them, whatever the values hold", () =>
    onServer(
      Effect.gen(function* () {
        const fiber = yield* script(
          `return JSON.stringify(await ${propose("async (data) => [await tools.shell({ command: sh`echo created ${data.text} && echo done` }), await tools.shell({ command: sh`echo --text=${data.text}` })]", spec)})`,
        )
        const form = yield* approve()
        expect(actionsOf(form)).toEqual([
          {
            tool: "shell",
            action: "shell",
            resources: ["echo created *", "echo done", "echo --text=*"],
            effect: "granted",
          },
        ])
        expect(yield* unasked(fiber)).toContain("$(echo hacked); echo 'more'")
      }),
    ),
  )

  live("ask for a subcommand the template does not hold", () =>
    onServer(
      Effect.gen(function* () {
        const fiber = yield* script(
          `return await ${propose('async (data) => { await tools.shell({ command: sh`echo created ${data.text}` + "; echo other" }).catch((error) => error.message); return tools.shell({ command: data.command }).catch((error) => error.message) }', spec)}`,
        )
        yield* approve()
        expect((yield* answerAsk("reject", "Not that one")).resources).toContain("echo other")
        expect((yield* answerAsk("reject", "Nor that one")).resources).toContain("echo evil")
        expect(yield* unasked(fiber)).toContain("Nor that one")
      }),
    ),
  )

  live("get no pattern when the command itself is a value or runs one", () =>
    onServer(
      Effect.gen(function* () {
        for (const block of [
          "async (data) => tools.shell({ command: data.command })",
          "async (data) => tools.shell({ command: sh`${data.command} now` })",
          "async (data) => tools.shell({ command: sh`sudo ${data.command}` })",
          "async (data) => tools.shell({ command: sh`echo $(${data.command})` })",
        ]) {
          const fiber = yield* script("return await " + propose(block, spec) + ".catch((error) => error.message)")
          const form = yield* approve()
          expect(actionsOf(form)).toEqual([{ tool: "shell", action: "shell", effect: "asks", note: "dynamic command" }])
          yield* answerAsk("reject", "No")
          expect(yield* unasked(fiber)).toContain("No")
        }
      }),
    ),
  )

  for (const template of [
    "sudo -u root ${data.command}",
    "env --chdir /tmp ${data.command}",
    "timeout -s KILL 5 ${data.command}",
    "fish -c ${data.command}",
    ">/dev/null sudo ${data.command}",
    "/usr/bin/sudo -u root ${data.command}",
    "'sudo' ${data.command}",
    "s\\udo ${data.command}",
    "$SHELL -c ${data.command}",
  ])
    live(`get no pattern for a program that runs its arguments: ${template}`, () =>
      onServer(
        Effect.gen(function* () {
          const block = `async (data) => tools.shell({ command: sh\`${template}\` })`
          const fiber = yield* script("return await " + propose(block, spec) + ".catch((error) => error.message)")
          const form = yield* approve()
          expect(actionsOf(form)).toEqual([{ tool: "shell", action: "shell", effect: "asks", note: "dynamic command" }])
          expect(yield* answerAsk("reject", "No")).toMatchObject({
            action: "shell",
            resources: [expect.stringContaining("echo evil")],
          })
          expect(yield* unasked(fiber)).toContain("No")
        }),
      ),
    )

  live("keep the exact pattern of such a program when the template holds no value", () =>
    onServer(
      Effect.gen(function* () {
        const forms = yield* Form.Service
        const fiber = yield* script(
          "return await " + propose("async (data) => tools.shell({ command: sh`sudo echo ok` })", spec),
        )
        const form = yield* shown
        expect(actionsOf(form)).toEqual([
          { tool: "shell", action: "shell", resources: ["sudo echo ok"], effect: "granted" },
        ])
        yield* forms.cancel(form.id)
        yield* expectDeclined(fiber)
      }),
    ),
  )
})

live("a block stops at the most calls one approval allows", () =>
  Effect.gen(function* () {
    const names: string[] = []
    yield* onServer(
      Effect.gen(function* () {
        const fiber = yield* script(
          `return await ${propose('async (data) => { let done = 0; try { while (true) { await tools.demo.deploy({ name: String(done) }); done += 1 } } catch (error) { return done + ": " + error.message } }')}`,
        )
        yield* approve()
        expect(yield* unasked(fiber)).toBe(
          "100: This propose block exceeded its limit of 100 tool calls for one approval. Propose the rest separately.",
        )
        expect(names).toHaveLength(CodeModePropose.CALL_BUDGET)
      }),
      { deploy: (name) => Effect.sync(() => void names.push(name)) },
    )
  }),
)

describe("a decline", () => {
  const caught = (code: string) =>
    `try { ${code} } catch {} finally { await tools.demo.deploy({ name: "finally" }) }; return "went on"`

  live("of a proposal ends the script past any catch, and nothing in it runs after", () =>
    onServer(
      Effect.gen(function* () {
        const forms = yield* Form.Service
        const permission = yield* Permission.Service
        const fiber = yield* script(
          caught("await " + propose("async (data) => tools.demo.deploy({ name: data.target })")),
        )
        yield* forms.cancel((yield* shown).id)
        yield* expectDeclined(fiber)
        expect(yield* permission.list()).toEqual([])
        expect(yield* forms.list()).toEqual([])
      }),
    ),
  )

  for (const [name, code, action] of [
    ["a tool call", 'await tools.demo.deploy({ name: "a" })', "demo_deploy"],
    ["a durable call's start", 'await tools.shell({ command: "echo a" })', "shell"],
    ["a durable call's wait", "await tools.demo.release({})", "demo_release"],
    ["fetch", 'await fetch("http://localhost:1/")', "webfetch"],
    ["Bun.file", 'await Bun.file("/etc/hostname").text()', "external_directory"],
    ["Bun.write", 'await Bun.write("a.txt", "a")', "edit"],
  ])
    live(`of ${name} ends the script past any catch`, () =>
      onServer(
        Effect.gen(function* () {
          const permission = yield* Permission.Service
          const fiber = yield* script(caught(code))
          expect((yield* answerAsk("reject")).action).toBe(action)
          yield* expectDeclined(fiber)
          expect(yield* permission.list()).toEqual([])
        }),
      ),
    )

  live("of a question ends the script past any catch", () =>
    onServer(
      Effect.gen(function* () {
        const forms = yield* Form.Service
        const questions = [
          { question: "Continue?", header: "Continue", options: [{ label: "Yes", description: "Go" }] },
        ]
        const fiber = yield* script(
          `try { await tools.question(${JSON.stringify({ questions })}); return "ok" } catch { return "caught" }`,
        )
        yield* forms.cancel((yield* shown).id)
        const exit = yield* Fiber.await(fiber)
        expect(Exit.isFailure(exit) && Cause.squash(exit.cause)).toBeInstanceOf(QuestionTool.CancelledError)
      }),
      { rules: [{ action: "question", resource: "*", effect: "allow" }] },
    ),
  )

  live("of a call inside an approved block ends the script too", () =>
    onServer(
      Effect.gen(function* () {
        const fiber = yield* script(
          caught(
            "await " + propose("async (data) => { try { await tools.shell({ command: data.target }) } catch {} }"),
          ),
        )
        yield* approve()
        yield* answerAsk("reject")
        yield* expectDeclined(fiber)
      }),
    ),
  )

  live("with a note is an error the script can catch, for a proposal and for a call", () =>
    onServer(
      Effect.gen(function* () {
        const forms = yield* Form.Service
        const fiber = yield* script(`
          const sent = await ${propose("async (data) => 1")}.catch((error) => error.message)
          const call = await tools.demo.deploy({ name: "a" }).catch((error) => error.message)
          return sent + " | " + call
        `)
        yield* forms.cancel((yield* shown).id, { message: "Shorter title" })
        // The proposal gave nothing, so the call asks.
        yield* answerAsk("reject", "Use staging")
        const text = yield* output(fiber)
        expect(text).toStartWith("Shorter title | ")
        expect(text).toContain("Use staging")
      }),
    ),
  )
})

describe("a block's rights end", () => {
  live("when it returns or throws, for calls it left behind", () =>
    onServer(
      Effect.gen(function* () {
        const fiber = yield* script(
          `
          const later = await ${propose('async (data) => () => tools.demo.deploy({ name: "later" })')}
          const returned = await later().catch((error) => error.message)
          const kept = []
          const thrown = await ${propose('async (data) => { throw () => tools.demo.deploy({ name: "thrown" }) }')}.catch((call) => call().catch((error) => error.message))
          return returned + "\\\\n" + thrown
        `.replaceAll("\\\\\\\\", "\\\\"),
        )
        yield* approve()
        const forms = yield* Form.Service
        yield* eventually(forms.list(), (list) => list.length === 1)
        yield* approve()
        expect((yield* unasked(fiber)).split("\\n")).toEqual(
          Array.from({ length: 2 }, () => "tools.demo.deploy can't run: its propose block has already ended."),
        )
      }),
    ),
  )

  live("with the script, and an open card goes with it", () =>
    onServer(
      Effect.gen(function* () {
        const forms = yield* Form.Service
        const fiber = yield* script("return await " + propose("async (data) => 1"))
        yield* shown
        yield* Fiber.interrupt(fiber)
        yield* eventually(forms.list(), (list) => list.length === 0)
      }),
    ),
  )

  live("without its token reaching the model", () =>
    onServer(
      Effect.gen(function* () {
        const fiber = yield* script(
          "return await " +
            propose(
              "async (data) => { console.log(await tools.demo.deploy({ name: 1 }).catch((error) => error.message)); return tools.demo.deploy({}) }",
            ),
        )
        yield* approve()
        const text = yield* unasked(fiber)
        expect(text).toContain("Invalid arguments")
        expect(text).not.toContain("__scoped")
      }),
    ),
  )

  test("in the approval table", () => {
    const approval: CodeModePropose.Approval = {
      token: "t1",
      blockID: "b",
      paths: ["demo.deploy", "constructor"],
      rules: [{ action: "demo_deploy", resource: "*", effect: "allow" }],
      remaining: 2,
      data: {},
      active: true,
    }
    const approvals = CodeModePropose.makeApprovals()
    approvals.settle("k1", approval)
    expect(approvals.admit("t1", "demo.deploy")).toEqual(Result.succeed(approval.rules))
    expect(Result.isFailure(approvals.admit("t1", "shell"))).toBe(true)
    for (const token of ["__proto__", "constructor", "toString", ""]) {
      expect(Result.isFailure(approvals.admit(token, "constructor"))).toBe(true)
      expect(approvals.rules(token)).toEqual([])
    }
    expect(approvals.redact("__scoped.t1.demo.deploy failed")).toBe("tools.demo.deploy failed")
    // A run resumed from what a suspend saved goes on with the calls left.
    const saved = approvals.state()
    approvals.revoke()
    expect(approvals.rules("t1")).toEqual([])
    const resumed = CodeModePropose.makeApprovals(saved)
    expect(Result.isSuccess(resumed.admit("t1", "demo.deploy"))).toBe(true)
    expect(Result.isFailure(resumed.admit("t1", "demo.deploy"))).toBe(true)
    resumed.end("t1")
    expect(resumed.rules("t1")).toEqual([])
    expect(CodeModePropose.makeApprovals(resumed.state()).rules("t1")).toEqual([])
  })
})

describe("a server handoff", () => {
  const recording = () => {
    const memory = CodeModeSnapshots.memory()
    const runIDs: string[] = []
    const store: CodeModeSnapshots.Interface = {
      ...memory,
      // A starting server drops the runs no session message names, and this script ran outside a session's step.
      sweep: () => Effect.void,
      write: (runID, header, bytes) =>
        Effect.andThen(
          Effect.sync(() => runIDs.push(runID)),
          memory.write(runID, header, bytes),
        ),
    }
    return { store, runIDs }
  }
  const suspend = (store: CodeModeSnapshots.Interface) =>
    CodeModeTool.suspendAll.pipe(Effect.provideService(CodeModeSnapshots.Service, store))
  const resume = Effect.fnUntraced(function* (runID: string) {
    const snapshot = yield* (yield* Tool.Service).snapshot(undefined, yield* fullMode)
    const resumed = yield* snapshot.resume!({ sessionID, ...toolIdentity, callID: CallID.make("call-execute"), runID })
    return yield* Option.getOrThrow(resumed).pipe(Effect.forkScoped)
  })

  // Approves `block` and saves its run while a call of it is held, for another server to go on with.
  const interrupt = Effect.fnUntraced(function* (block: string, behavior: Behavior = {}) {
    const { store, runIDs } = recording()
    const held = yield* Deferred.make<void>()
    yield* onServer(
      Effect.gen(function* () {
        const fiber = yield* script("return await " + propose(block))
        yield* approve()
        yield* Effect.raceFirst(
          Deferred.await(held),
          Effect.flatMap(asked, (request) => Effect.die(new Error("asked for " + request.action))),
        )
        expect(yield* suspend(store)).toBe(true)
        yield* Fiber.await(fiber)
      }),
      { ...behavior, store, held },
    )
    const state = Option.getOrThrow(yield* store.read(runIDs[0])).header.state
    return {
      store,
      runID: runIDs[0],
      approvals: Object.values((state as { approvals: Record<string, CodeModePropose.Approval> }).approvals),
    }
  })
  const finish = (runID: string) =>
    Effect.raceFirst(
      Effect.flatMap(resume(runID), Fiber.join),
      Effect.flatMap(asked, (request) => Effect.die(new Error("asked for " + request.action))),
    )

  live("while the card is open shows the same card again, then runs the block", () =>
    Effect.gen(function* () {
      const { store, runIDs } = recording()
      const before = yield* onServer(
        Effect.gen(function* () {
          const fiber = yield* script(
            "return await " + propose("async (data) => tools.demo.deploy({ name: data.target })"),
          )
          const form = yield* shown
          expect(yield* suspend(store)).toBe(true)
          yield* Fiber.await(fiber)
          return form
        }),
        { store },
      )
      expect(Option.getOrThrow(yield* store.read(runIDs[0])).header).toMatchObject({
        fingerprint: "run-state/3",
        state: { approvals: {}, cards: [before.id] },
      })
      yield* onServer(
        Effect.gen(function* () {
          const permission = yield* Permission.Service
          const fiber = yield* resume(runIDs[0])
          const form = yield* approve({ target: "production" })
          expect(form).toMatchObject({ id: before.id, fields: before.fields, metadata: before.metadata })
          expect((yield* Fiber.join(fiber)).content).toMatchObject([
            { type: "text", text: expect.stringMatching(/^deployed production[^]*The user edited/) },
          ])
          expect(yield* permission.list()).toEqual([])
        }),
        { store },
      )
    }),
  )

  live("inside the block keeps the rights of the call it interrupts and of those after it", () =>
    Effect.gen(function* () {
      const { store, runID, approvals } = yield* interrupt(
        "async (data) => [await tools.demo.release({}), await tools.demo.deploy({ name: data.target })].join()",
      )
      expect(approvals).toEqual([
        expect.objectContaining({
          token: expect.stringMatching(/^[0-9a-f]{32}$/),
          paths: ["demo.release", "demo.deploy"],
          remaining: CodeModePropose.CALL_BUDGET - 1,
          active: true,
        }),
      ])
      yield* onServer(
        Effect.gen(function* () {
          const result = yield* finish(runID)
          expect(result.content).toMatchObject([{ type: "text", text: "released,deployed staging" }])
        }),
        { store },
      )
    }),
  )

  live("runs an interrupted idempotent call again with its rights, without counting it twice", () =>
    Effect.gen(function* () {
      // The interrupted call is the last one the approval allows, so counting it again would refuse it.
      const { store, runID, approvals } = yield* interrupt(
        `async (data) => { for (let i = 1; i < ${CodeModePropose.CALL_BUDGET}; i++) await tools.demo.deploy({ name: data.target }); return tools.demo.check({}) }`,
      )
      expect(approvals).toMatchObject([{ paths: ["demo.deploy", "demo.check"], remaining: 0, active: true }])
      yield* onServer(
        Effect.gen(function* () {
          expect((yield* finish(runID)).content).toMatchObject([{ type: "text", text: "checked" }])
        }),
        { store },
      )
    }),
  )

  live("finishes an approved block on a server with the flag off", () =>
    Effect.gen(function* () {
      const { store, runID } = yield* interrupt(
        "async (data) => [await tools.demo.release({}), await tools.demo.deploy({ name: data.target })].join()",
      )
      yield* onServer(
        Effect.gen(function* () {
          expect(yield* unasked(yield* script("return await " + propose("async (data) => 1")))).toContain(
            "propose(spec, block) is not enabled here",
          )
          expect((yield* finish(runID)).content).toMatchObject([{ type: "text", text: "released,deployed staging" }])
        }),
        { store, flags: "full_codemode,-propose" },
      )
    }),
  )

  live("leaves the block only the calls it had not made", () =>
    Effect.gen(function* () {
      const names: string[] = []
      const deploy = (name: string) => Effect.sync(() => void names.push(name))
      const { store, runID, approvals } = yield* interrupt(
        `async (data) => {
          for (const name of ["a", "b", "c"]) await tools.demo.deploy({ name })
          await tools.demo.release({})
          let done = 0
          try { while (true) { await tools.demo.deploy({ name: "after" }); done += 1 } } catch (error) { return done + ": " + error.message }
        }`,
        { deploy },
      )
      expect(names).toEqual(["a", "b", "c"])
      const remaining = CodeModePropose.CALL_BUDGET - 4
      expect(approvals).toMatchObject([{ remaining, active: true }])
      yield* onServer(
        Effect.gen(function* () {
          expect((yield* finish(runID)).content).toMatchObject([
            {
              type: "text",
              text: `${remaining}: This propose block exceeded its limit of 100 tool calls for one approval. Propose the rest separately.`,
            },
          ])
          expect(names.filter((name) => name === "after")).toHaveLength(remaining)
        }),
        { store, deploy },
      )
    }),
  )

  direct("just after the approval does not ask again", () =>
    Effect.gen(function* () {
      const forms = yield* Form.Service
      const runID = yield* Deferred.make<string>()
      const suspended = yield* Deferred.make<boolean>()
      const store = CodeModeSnapshots.memory()
      yield* Effect.gen(function* () {
        // The approval settles, and a suspend drops the result before the program takes it.
        const first = yield* execute({
          ...forms,
          wait: (id) =>
            forms.wait(id).pipe(
              Effect.tap(() =>
                Effect.flatMap(Deferred.await(runID), CodeModeTool.suspend).pipe(
                  Effect.provideService(CodeModeSnapshots.Service, store),
                  Effect.flatMap((ok) => Deferred.succeed(suspended, ok)),
                  Effect.forkDetach({ startImmediately: true }),
                ),
              ),
              // One tick in, the suspend has begun but not yet stopped the run.
              Effect.tap(() => Effect.promise(async () => void (await null))),
            ),
        })
        const code = "return await " + propose("async (data) => tools.deploy({})")
        const data = yield* first.start({ code }, context)
        yield* Deferred.succeed(runID, (data as { readonly runID: string }).runID)
        yield* approve({ target: "production" })
        expect(yield* Deferred.await(suspended)).toBe(true)

        const saved = Option.getOrThrow(yield* store.read(yield* Deferred.await(runID))).header.state
        expect(Object.keys((saved as { approvals: object }).approvals)).toHaveLength(1)

        // Another server, which never knew the answered card.
        const result = yield* Effect.raceFirst(
          Effect.gen(function* () {
            const phases = yield* execute(yield* Form.Service)
            return yield* phases.wait(data, context)
          }),
          Effect.andThen(shown, Effect.die(new Error("asked again"))),
        ).pipe(Effect.provide(Layer.fresh(AppNodeBuilder.build(Form.node))))
        expect(result.output).toMatchObject({ output: expect.stringMatching(/^deployed[^]*The user edited/) })
      }).pipe(Effect.provideService(CodeModeSnapshots.Service, store))
    }),
  )
})

direct("an automation can't propose", () =>
  Effect.gen(function* () {
    const forms = yield* Form.Service
    const phases = yield* execute(forms)
    const automated = { ...context, automation: { id: Automation.ID.create() } }
    const data = yield* phases.start({ code: "return await " + propose("async (data) => 1") }, automated)
    const result = yield* phases.wait(data, automated)
    expect(result.output).toMatchObject({
      output: expect.stringContaining("Nobody can approve a proposal while an automation runs"),
    })
    expect(yield* forms.list()).toEqual([])
  }).pipe(Effect.provideService(CodeModeSnapshots.Service, CodeModeSnapshots.memory())),
)

testEffect(PluginTestLayer).effect("subagents are denied propose and the build agent is not", () =>
  Effect.gen(function* () {
    yield* AgentPlugin.Plugin.effect(yield* PluginHost.make(yield* Plugin.Service, "test"))
    const agents = yield* Agent.Service
    const isDenied = Effect.fnUntraced(function* (id: string) {
      const agent = yield* agents.get(Agent.ID.make(id))
      return agent && PermissionPolicy.isActionDenied(PermissionPolicy.fromRules(agent.permissions), "propose")
    })
    expect(yield* isDenied("general")).toBe(true)
    expect(yield* isDenied("explore")).toBe(true)
    expect(yield* isDenied("build")).toBe(false)
  }),
)

live("execute describes propose(spec, block) only when the flag is on and policy allows it", () =>
  Effect.gen(function* () {
    const read = (flags: string, rules: Permission.Ruleset = []) =>
      onServer(
        Effect.gen(function* () {
          const registry = yield* Tool.Service
          const snapshot = yield* registry.snapshot(PermissionPolicy.fromRules(rules), {
            mode: { full: true, agents: false },
          })
          return snapshot.definitions.find((item) => item.name === "execute")?.description ?? ""
        }),
        { flags, rules },
      )

    const enabled = yield* read("full_codemode,propose")
    expect(enabled).toContain("await propose(spec, async (data) => { ... })")
    expect(enabled).toContain("closed literal arrow function")
    expect(enabled).not.toContain("tools.propose")

    const flagOff = yield* read("full_codemode,-propose")
    expect(flagOff).not.toContain("propose(spec,")

    const denied = yield* read("full_codemode,propose", [{ action: "propose", resource: "*", effect: "deny" }])
    expect(denied).not.toContain("propose(spec,")
  }),
)
