import { describe, expect, test } from "bun:test"
import { Cause, Deferred, Effect, Exit, Fiber, Layer, Option, Schema } from "effect"
import { Agent } from "@opencode/core/agent"
import { Bus } from "@opencode/core/bus"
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
import { PluginHost } from "@opencode/core/plugin/host"
import { PluginSupervisor } from "@opencode/core/plugin/supervisor"
import { Propose } from "@opencode/core/propose"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { RipgrepBinary } from "@opencode/core/ripgrep/binary"
import { Shell } from "@opencode/core/shell"
import { ShellSelect } from "@opencode/core/shell/select"
import { Tool } from "@opencode/core/tool"
import { ProposeTool } from "@opencode/core/tool/plugin/propose"
import { ShellTool } from "@opencode/core/tool/plugin/shell"
import { Automation } from "@opencode/schema/automation"
import { CallID, durablePhases, idempotent } from "@opencode/schema/tool"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { tempGlobalLayer } from "./fixture/global"
import { offlineModels } from "./fixture/models"
import { disabledPersistentPtyLayer } from "./fixture/persistent-pty"
import { tmpdirScoped } from "./fixture/tmpdir"
import { testEffect } from "./lib/effect"
import { eventually } from "./lib/eventually"
import { permissionLayer } from "./lib/permission"
import {
  executeTool,
  noToolCalls,
  registerToolPlugin,
  toolDefinitions,
  toolIdentity,
  toolNodeReplacements,
} from "./lib/tool"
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

test("allow takes named actions with resources, and becomes rules for every resource left out", () => {
  const check = (...allow: Propose.Input["allow"] & {}) => Propose.validate({ title: "t", data: { a: "x" }, allow })
  expect(check({ action: "shell", resources: ["gh pr create *"] }, { action: "demo_deploy" })).toBeUndefined()
  for (const action of ["", "  ", " shell"])
    expect(check({ action })).toBe(
      `allow has the action "${action}", which must be a permission name with no space around it`,
    )
  expect(check({ action: "shell", resources: [] })).toBe(
    'allow gives "shell" no resources: leave resources out to allow them all',
  )
  expect(check({ action: "shell", resources: ["ls", " "] })).toBe('allow gives "shell" an empty resource')
  expect(Propose.toPermissionRules()).toEqual([])
  expect(
    Propose.toPermissionRules([{ action: "shell", resources: ["ls", "gh *"] }, { action: "demo_deploy" }]),
  ).toEqual([
    { action: "shell", resource: "ls", effect: "allow" },
    { action: "shell", resource: "gh *", effect: "allow" },
    { action: "demo_deploy", resource: "*", effect: "allow" },
  ])
})

test("plainMessage lists read-only values, tables and permission rules", () => {
  expect(
    Propose.plainMessage({
      ...input,
      allow: [{ action: "shell", resources: ["gh issue create *"] }, { action: "webfetch" }],
    }),
  ).toBe(
    [
      "repo: acme/web",
      "issues:",
      "- title=Fix login, priority=1",
      "- title=Fix logout, priority=2, url=https://example.com",
      "Approving allows for this script:",
      "- shell: gh issue create *",
      "- webfetch: *",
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

const sessionID = Session.ID.make("ses_propose_tool_test")
const small: Propose.Input = {
  title: "Create pull request",
  data: { title: "feat: cards", head: "cards" },
  editable: ["title"],
  allow: [{ action: "shell", resources: ["gh pr create *"] }],
}

const proposeNode = makeLocationNode({
  name: "test/propose-tool-plugin",
  layer: Layer.effectDiscard(registerToolPlugin(ProposeTool.Plugin)),
  deps: [Tool.node, Permission.node, Form.node, Flag.node],
})
const toolLayer = (flags: string, permission = permissionLayer({ assert: () => Effect.void })) =>
  AppNodeBuilder.build(LayerNode.group([Tool.node, Form.node, proposeNode]), [
    ...toolNodeReplacements(permission),
    Flag.node.replace(Flag.testLayer([], { overrides: flags })),
  ])

const it = testEffect(toolLayer("propose"))
const off = testEffect(toolLayer("all,-propose"))
const denied = testEffect(
  toolLayer(
    "propose",
    permissionLayer({
      assert: (input) =>
        Effect.fail(new Permission.BlockedError({ rules: [], permission: input.action, resources: input.resources })),
    }),
  ),
)

const call = Effect.fnUntraced(function* (code: string) {
  return yield* executeTool(yield* Tool.Service, {
    sessionID,
    ...toolIdentity,
    call: { type: "tool-call", id: "call-execute", name: "execute", input: { code } },
  })
})

const shown = Effect.gen(function* () {
  const forms = yield* Form.Service
  return (yield* eventually(forms.list({ sessionID }), (list) => list.length > 0))[0]
})

const phases = Effect.gen(function* () {
  const tool = (yield* (yield* Tool.Service).list()).find((tool) => tool.name === ProposeTool.name)
  const durable = durablePhases(tool?.execute)
  if (!durable) return yield* Effect.die(new Error("propose is not durable"))
  return durable
})

const context: Tool.Context = {
  sessionID,
  ...toolIdentity,
  id: CallID.make("call_propose"),
  progress: () => Effect.void,
  tool: noToolCalls,
}

describe("ProposeTool", () => {
  it.live("continues the script with the proposed values when the user changes nothing", () =>
    Effect.gen(function* () {
      const forms = yield* Form.Service
      const fiber = yield* call(`return (await tools.propose(${JSON.stringify(small)}))`).pipe(Effect.forkScoped)
      const form = yield* shown
      expect(form).toMatchObject({
        sessionID,
        title: small.title,
        metadata: {
          kind: "propose",
          tool: { messageID: toolIdentity.messageID, id: "call-execute" },
          message: "head: cards\nApproving allows for this script:\n- shell: gh pr create *",
          allow: small.allow,
        },
        fields: [
          { key: "title", default: "feat: cards", readOnly: false },
          { key: "head", default: "cards", readOnly: true },
        ],
      })
      yield* forms.reply({ id: form.id, answer: { title: "feat: cards" } })
      const result = yield* Fiber.join(fiber)
      expect(JSON.parse(result.output.output)).toEqual({ data: small.data })
    }),
  )

  it.live("gives the script the edited values and tells the model about them", () =>
    Effect.gen(function* () {
      const forms = yield* Form.Service
      const fiber = yield* call(`return (await tools.propose(${JSON.stringify(small)})).data.title`).pipe(
        Effect.forkScoped,
      )
      yield* forms.reply({ id: (yield* shown).id, answer: { title: "feat: propose" } })
      const result = yield* Fiber.join(fiber)
      expect(result.output.output).toStartWith("feat: propose")
      expect(result.output.output).toContain('Approved values that differ from yours: {"title":"feat: propose"}')
    }),
  )

  it.live("runs as a direct tool when Code Mode is denied", () =>
    Effect.gen(function* () {
      const forms = yield* Form.Service
      const registry = yield* Tool.Service
      const snapshot = yield* registry.snapshot(
        PermissionPolicy.fromRules([{ action: "execute", resource: "*", effect: "deny" }]),
      )
      expect(snapshot.definitions.map((tool) => tool.name)).toEqual(["propose"])
      const fiber = yield* snapshot
        .execute({
          sessionID,
          ...toolIdentity,
          call: { type: "tool-call", id: "call-direct", name: "propose", input: small },
        })
        .pipe(Effect.forkScoped)
      const form = yield* shown
      expect(form.metadata?.tool).toEqual({ messageID: toolIdentity.messageID, id: "call-direct" })
      yield* forms.reply({ id: form.id, answer: { title: "feat: propose" } })
      const data = { title: "feat: propose", head: "cards" }
      const edited = { title: "feat: propose" }
      const result = yield* Fiber.join(fiber)
      expect(result).toMatchObject({
        output: { data, edited },
        metadata: { edited, note: expect.stringContaining(JSON.stringify(edited)) },
      })
      expect(result.content).toMatchObject([{ type: "text", text: expect.stringContaining("The user edited") }])
    }),
  )

  it.live("fails the call with the user's note when the proposal is sent back", () =>
    Effect.gen(function* () {
      const forms = yield* Form.Service
      const code = `try { await tools.propose(${JSON.stringify(small)}) } catch (error) { return "sent back: " + error.message }`
      const fiber = yield* call(code).pipe(Effect.forkScoped)
      yield* forms.cancel((yield* shown).id, { message: "Shorter title" })
      expect((yield* Fiber.join(fiber)).output.output).toContain("sent back: Shorter title")
    }),
  )

  it.live("rejects like a declined permission", () =>
    Effect.gen(function* () {
      const forms = yield* Form.Service
      const durable = yield* phases
      const direct = yield* durable.wait(yield* durable.start(small, context), context).pipe(Effect.forkScoped)
      yield* forms.cancel((yield* shown).id)
      const exit = yield* Fiber.await(direct)
      expect(Exit.hasDies(exit)).toBe(true)
      expect(Exit.isFailure(exit) && Cause.squash(exit.cause)).toBeInstanceOf(Permission.DeclinedError)

      // Code Mode turns the decline into an error of the call, so the approved work after it never runs.
      const fiber = yield* call(`await tools.propose(${JSON.stringify(small)}); return "created"`).pipe(
        Effect.forkScoped,
      )
      yield* forms.cancel((yield* shown).id)
      const result = yield* Fiber.join(fiber)
      expect(result.output.error).toBe(true)
      expect(result.output.output).toContain("DeclinedError")
      expect(result.output.output).not.toContain("created")
    }),
  )

  it.live("shows the same card again when a fresh server waits on a saved call", () =>
    Effect.gen(function* () {
      const saved = yield* phases.pipe(
        Effect.flatMap((durable) => durable.start(small, context)),
        Effect.provide(Layer.fresh(toolLayer("propose"))),
      )
      const forms = yield* Form.Service
      expect(yield* forms.list()).toEqual([])
      const durable = yield* phases
      const data: Schema.Json = JSON.parse(JSON.stringify(saved))
      const fiber = yield* durable.wait(data, context).pipe(Effect.forkScoped)
      const form = yield* shown
      expect(saved).toMatchObject({ formID: form.id, fields: form.fields })
      expect(form.metadata).toMatchObject({ kind: "propose", allow: small.allow })
      yield* forms.reply({ id: form.id, answer: { title: "feat: propose" } })
      expect(yield* Fiber.join(fiber)).toMatchObject({ output: { edited: { title: "feat: propose" } } })
    }),
  )

  it.live("shows a card with an empty required cell and approves it only once filled in", () =>
    Effect.gen(function* () {
      const forms = yield* Form.Service
      const durable = yield* phases
      const links = [{ name: "docs", site: "" }]
      const saved = yield* durable.start(
        {
          title: "Add links",
          data: { links },
          fields: [{ key: "links.site", kind: "url", required: true }],
          editable: ["links.site"],
        },
        context,
      )
      const id = (yield* shown).id
      expect(yield* forms.reply({ id, answer: {} }).pipe(Effect.flip)).toMatchObject({
        message: "Missing required form field: links",
      })
      const site = "https://example.com"
      yield* forms.reply({ id, answer: { links: [{ id: "r0", cells: { name: "docs", site } }] } })
      expect((yield* durable.wait(saved, context)).output).toEqual({
        data: { links: [{ name: "docs", site }] },
        edited: { links: [{ name: "docs", site }] },
      })
    }),
  )

  it.live("keeps the card when a wait is interrupted and removes it on cancel", () =>
    Effect.gen(function* () {
      const forms = yield* Form.Service
      const durable = yield* phases
      const saved = yield* durable.start(small, context)
      const fiber = yield* durable.wait(saved, context).pipe(Effect.forkScoped({ startImmediately: true }))
      yield* Fiber.interrupt(fiber)
      expect(yield* forms.list()).toHaveLength(1)
      yield* durable.cancel(saved, context)
      expect(yield* forms.list()).toEqual([])
      // Settled already, so a late cancel changes nothing.
      yield* durable.cancel(saved, context)
    }),
  )

  it.live("fails without a card in an automation and for an invalid proposal", () =>
    Effect.gen(function* () {
      const forms = yield* Form.Service
      const durable = yield* phases
      const automation = { id: Automation.ID.create() }
      expect(yield* durable.start(small, { ...context, automation }).pipe(Effect.flip)).toMatchObject({
        message: "Nobody can approve a proposal while an automation runs",
      })
      expect(yield* durable.start({ ...small, editable: ["body"] }, context).pipe(Effect.flip)).toMatchObject({
        message: 'Invalid proposal: editable names "body", which is neither a data key nor a "list.column"',
      })
      expect(yield* forms.list()).toEqual([])
    }),
  )

  it.effect("is pinned in the Code Mode catalog unless a rule denies it", () =>
    Effect.gen(function* () {
      const registry = yield* Tool.Service
      const catalog = (yield* registry.snapshot()).codeModeCatalog
      expect(catalog?.tools).toMatchObject([{ type: "tool", name: "propose", pinned: true }])
      const rules: Permission.Ruleset = [
        { action: "propose", resource: "*", effect: "deny" },
        { action: "execute", resource: "*", effect: "deny" },
      ]
      expect(yield* toolDefinitions(registry, rules)).toEqual([])
    }),
  )

  off.effect("is not registered with the flag off", () =>
    Effect.gen(function* () {
      expect(yield* (yield* Tool.Service).list()).toEqual([])
    }),
  )

  denied.effect("shows no card when its permission is denied", () =>
    Effect.gen(function* () {
      const forms = yield* Form.Service
      const durable = yield* phases
      expect(yield* durable.start(small, context).pipe(Effect.flip)).toMatchObject({
        message: "Permission denied: propose",
      })
      expect(yield* forms.list()).toEqual([])
    }),
  )
})

// The real registry, permissions and shell of a Location. `demo.deploy` asks as an MCP tool does, and `hold` stays
// running until a server that resumes the script runs it again.
const server = (store: CodeModeSnapshots.Interface, held?: Deferred.Deferred<void>) =>
  AppNodeBuilder.build(
    LayerNode.group([
      Bus.node,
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
      Global.node.replace(tempGlobalLayer),
      PersistentPty.node.replace(disabledPersistentPtyLayer),
      PluginSupervisor.node.replace(
        makeLocationNode({
          name: "test/propose-shell-plugins",
          layer: Layer.effectDiscard(
            Effect.gen(function* () {
              yield* registerToolPlugin(ProposeTool.Plugin)
              yield* registerToolPlugin(ShellTool.Plugin)
              const permission = yield* Permission.Service
              const registry = yield* Tool.Service
              yield* registry.transform((editor) => {
                editor.add({
                  name: "deploy",
                  options: { namespace: "demo" },
                  description: "Deploy",
                  input: Schema.Struct({}),
                  execute: (_, context) =>
                    permission
                      .assertEditable({
                        action: "demo_deploy",
                        resources: ["*"],
                        fields: [],
                        ...Permission.invocation(context),
                      })
                      .pipe(
                        Effect.mapError((error) => new Tool.Error({ message: error.message, error })),
                        Effect.as({ content: "deployed" }),
                      ),
                })
                editor.add({
                  name: "hold",
                  description: "Hold",
                  input: Schema.Struct({}),
                  execute: idempotent<{}>(() =>
                    held
                      ? Deferred.succeed(held, undefined).pipe(Effect.andThen(Effect.never))
                      : Effect.succeed({ content: "resumed" }),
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
  ).pipe(Layer.provide(Layer.succeed(Flag.Overrides, "propose,full_codemode")), Layer.fresh)

// Runs `body` in a session of its own on a fresh server, whose rules ask for everything but the proposal itself.
const onServer = <A, E, R>(
  body: Effect.Effect<A, E, R>,
  store = CodeModeSnapshots.memory(),
  held?: Deferred.Deferred<void>,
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
          agent.permissions = [
            { action: "propose", resource: "*", effect: "allow" },
            { action: "shell", resource: "echo secret*", effect: "deny" },
          ]
        }),
      )
      return yield* body
    }).pipe(Effect.provide(locations.get(location)), Effect.ensuring(locations.invalidate(location)))
  }).pipe(Effect.scoped, Effect.provide(server(store, held)))

const fullMode = Effect.map(CodeModeTool.services, (services) => ({ mode: { full: true, agents: false }, services }))

const script = Effect.fnUntraced(function* (code: string, id = "call-execute") {
  return yield* executeTool(
    yield* Tool.Service,
    { sessionID, ...toolIdentity, call: { type: "tool-call", id, name: "execute", input: { code } } },
    yield* fullMode,
  ).pipe(Effect.forkScoped)
})

const asked = Effect.gen(function* () {
  const permission = yield* Permission.Service
  return (yield* eventually(permission.list(), (list) => list.length > 0))[0]
})

const deploy: Propose.Input = {
  title: "Deploy",
  data: { target: "production" },
  allow: [{ action: "shell", resources: ["echo created *"] }, { action: "demo_deploy" }],
}

describe("an approved proposal's allow rules", () => {
  const live = testEffect(Layer.empty).live

  live("let the script's matching calls run without a second prompt, and nothing else", () =>
    onServer(
      Effect.gen(function* () {
        const forms = yield* Form.Service
        const permission = yield* Permission.Service
        const fiber = yield* script(`
          await tools.propose(${JSON.stringify(deploy)})
          const shell = await tools.shell({ command: "echo created one" })
          const deployed = await tools.demo.deploy({})
          const denied = await tools.shell({ command: "echo secret" }).catch((error) => error.message)
          const other = await tools.shell({ command: "echo other" }).catch((error) => error.message)
          return [shell, deployed, denied, other].map((item) => JSON.stringify(item)).join("\\n")
        `)
        yield* forms.reply({ id: (yield* shown).id, answer: {} })
        // The first prompt is already the unlisted command's.
        const request = yield* asked
        expect(request).toMatchObject({ action: "shell", resources: ["echo other"], source: { id: "call-execute" } })
        yield* permission.reply({ requestID: request.id, reply: "reject", message: "Not that one" })
        const [shell, deployed, denied, other] = (yield* Fiber.join(fiber)).output.output.split("\n")
        expect(shell).toContain("created one")
        expect(deployed).toBe('"deployed"')
        expect(denied).toContain("Permission denied: shell")
        expect(other).toContain("Not that one")

        // Another script starts with no rules of its own.
        const next = yield* script("return await tools.demo.deploy({})", "call-next")
        yield* permission.reply({ requestID: (yield* asked).id, reply: "once" })
        expect((yield* Fiber.join(next)).output.output).toBe("deployed")
      }),
    ),
  )

  for (const message of ["Not yet", undefined])
    live(`give nothing when the proposal is ${message ? "sent back" : "rejected"}`, () =>
      onServer(
        Effect.gen(function* () {
          const forms = yield* Form.Service
          const permission = yield* Permission.Service
          const fiber = yield* script(`
            try { await tools.propose(${JSON.stringify(deploy)}) } catch {}
            return await tools.demo.deploy({})
          `)
          yield* forms.cancel((yield* shown).id, message ? { message } : undefined)
          const request = yield* asked
          expect(request.action).toBe("demo_deploy")
          yield* permission.reply({ requestID: request.id, reply: "once" })
          expect((yield* Fiber.join(fiber)).output.output).toBe("deployed")
        }),
      ),
    )

  live("still hold when another server resumes the script after a handoff", () =>
    Effect.gen(function* () {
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
      const held = yield* Deferred.make<void>()
      yield* onServer(
        Effect.gen(function* () {
          const forms = yield* Form.Service
          const fiber = yield* script(`
            await tools.propose(${JSON.stringify(deploy)})
            await tools.hold({})
            const shell = await tools.shell({ command: "echo created two" })
            return JSON.stringify(shell) + await tools.demo.deploy({})
          `)
          yield* forms.reply({ id: (yield* shown).id, answer: {} })
          yield* Deferred.await(held)
          expect(yield* CodeModeTool.suspendAll.pipe(Effect.provideService(CodeModeSnapshots.Service, store))).toBe(
            true,
          )
          expect(Exit.isFailure(yield* Fiber.await(fiber))).toBe(true)
        }),
        store,
        held,
      )
      expect(runIDs).toHaveLength(1)
      expect(Option.getOrThrow(yield* store.read(runIDs[0])).header).toMatchObject({
        fingerprint: "run-state/2",
        state: { grants: Propose.toPermissionRules(deploy.allow) },
      })
      yield* onServer(
        Effect.gen(function* () {
          const snapshot = yield* (yield* Tool.Service).snapshot(undefined, yield* fullMode)
          const resumed = yield* snapshot.resume!({
            sessionID,
            ...toolIdentity,
            callID: CallID.make("call-execute"),
            runID: runIDs[0],
          })
          const result = yield* Effect.raceFirst(
            Option.getOrThrow(resumed),
            Effect.flatMap(asked, (request) => Effect.die(new Error(`asked for ${request.action}`))),
          )
          expect(result.content).toMatchObject([{ type: "text", text: expect.stringMatching(/created two.*deployed/) }])
        }),
        store,
      )
    }),
  )
})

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
