import { describe, expect } from "bun:test"
import { Deferred, Effect, Exit, Fiber } from "effect"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Bus } from "@opencode/core/bus"
import { Form } from "@opencode/core/form"
import { SessionSchema } from "@opencode/core/session/schema"
import { testEffect } from "./lib/effect"

const forms = AppNodeBuilder.build(LayerNode.group([Bus.node, Form.node]))
const it = testEffect(forms)

const formID = Form.ID.create("frm_test")
const input = {
  id: formID,
  sessionID: SessionSchema.ID.make("ses_test"),
  title: "Test form",
  fields: [{ key: "name", type: "string", required: true }],
} satisfies Form.CreateInput

const first = { id: "r1", cells: { path: "a.ts", lines: 3 } }
const second = { id: "r2", cells: { path: "b.ts", lines: 5, note: "old" } }
const table = {
  key: "files",
  type: "table",
  columns: [
    { key: "path", type: "string", readOnly: true },
    { key: "lines", type: "integer", required: true, minimum: 1 },
    { key: "note", type: "string" },
    { key: "owner", type: "string", required: true, readOnly: true },
  ],
  rows: [first, second],
} satisfies Form.TableField

describe("Form", () => {
  it.effect("validates absolute URI formats without restricting schemes", () =>
    Effect.sync(() => {
      const fields = [{ key: "uri", type: "string", format: "uri" }] satisfies ReadonlyArray<Form.Field>

      expect(Form.validateAnswer(fields, { uri: "https://example.com/path" })).toBeUndefined()
      expect(Form.validateAnswer(fields, { uri: "mailto:user@example.com" })).toBeUndefined()
      expect(Form.validateAnswer(fields, { uri: "relative/path" })).toBe("Expected URI for form field: uri")
      expect(Form.validateAnswer(fields, { uri: "://invalid" })).toBe("Expected URI for form field: uri")
    }),
  )

  it.effect("returns a terminal cancelled state from ask", () =>
    Effect.gen(function* () {
      const service = yield* Form.Service
      const bus = yield* Bus.Service
      const created = yield* Deferred.make<Form.Info>()
      const unsubscribe = yield* bus.listen((event) =>
        event.type === Form.Event.Created.type
          ? Deferred.succeed(created, (event.data as { readonly form: Form.Info }).form).pipe(Effect.asVoid)
          : Effect.void,
      )
      yield* Effect.addFinalizer(() => unsubscribe)
      const fiber = yield* service.ask(input).pipe(Effect.forkScoped)
      const form = yield* Deferred.await(created)

      yield* service.cancel(form.id)

      expect(yield* Fiber.join(fiber)).toEqual({ status: "cancelled" })
      expect(yield* service.state(form.id)).toEqual({ status: "cancelled" })
    }),
  )

  it.effect("supports the temporary global mcp elicitation owner", () =>
    Effect.gen(function* () {
      const service = yield* Form.Service
      const created = yield* service.create({
        sessionID: "global",
        title: "MCP input",
        fields: [{ key: "name", type: "string", required: true }],
      })
      expect(created.sessionID).toBe("global")
      expect(created.title).toBe("MCP input")

      const owned = yield* service.list({ sessionID: "global" })
      expect(owned.map((form) => form.id)).toEqual([created.id])
      expect(yield* service.list({ sessionID: "other" })).toEqual([])

      yield* service.reply({ id: created.id, answer: { name: "Ava" } })
      expect(yield* service.state(created.id)).toEqual({ status: "answered", answer: { name: "Ava" } })

      const externalOnly = yield* service.create({
        sessionID: "global",
        title: "External setup",
        fields: [{ key: "setup", type: "external", url: "https://example.com/setup" }],
      })
      yield* service.reply({ id: externalOnly.id, answer: { setup: true } })
      expect(yield* service.state(externalOnly.id)).toEqual({ status: "answered", answer: { setup: true } })
    }),
  )

  it.effect("gates required fields and rejects inactive answers via when", () =>
    Effect.gen(function* () {
      const service = yield* Form.Service
      const created = yield* service.create({
        sessionID: "global",
        title: "Conditional form",
        fields: [
          { key: "confirm", type: "boolean", required: true },
          { key: "reason", type: "string", required: true, when: [{ key: "confirm", op: "eq", value: false }] },
        ],
      })

      const inactive = yield* service
        .reply({ id: created.id, answer: { confirm: true, reason: "x" } })
        .pipe(Effect.flip)
      expect(inactive).toEqual(
        new Form.InvalidAnswerError({ id: created.id, message: "Form field is not active: reason" }),
      )

      const missing = yield* service.reply({ id: created.id, answer: { confirm: false } }).pipe(Effect.flip)
      expect(missing).toEqual(
        new Form.InvalidAnswerError({ id: created.id, message: "Missing required form field: reason" }),
      )

      yield* service.reply({ id: created.id, answer: { confirm: false, reason: "not ready" } })
      expect(yield* service.state(created.id)).toEqual({
        status: "answered",
        answer: { confirm: false, reason: "not ready" },
      })
    }),
  )

  it.effect("evaluates when against multiselect answers as inclusion", () =>
    Effect.gen(function* () {
      const service = yield* Form.Service
      const options = [
        { value: "go", label: "Go" },
        { value: "ts", label: "TypeScript" },
      ]
      const created = yield* service.create({
        sessionID: "global",
        title: "Multiselect form",
        fields: [
          { key: "langs", type: "multiselect", options },
          { key: "goVersion", type: "string", required: true, when: [{ key: "langs", op: "eq", value: "go" }] },
        ],
      })

      const missing = yield* service.reply({ id: created.id, answer: { langs: ["go", "ts"] } }).pipe(Effect.flip)
      expect(missing).toEqual(
        new Form.InvalidAnswerError({ id: created.id, message: "Missing required form field: goVersion" }),
      )

      yield* service.reply({ id: created.id, answer: { langs: ["ts"] } })
      expect(yield* service.state(created.id)).toEqual({ status: "answered", answer: { langs: ["ts"] } })
    }),
  )

  it.effect("requires every when condition to match and treats empty when as active", () =>
    Effect.gen(function* () {
      const service = yield* Form.Service
      const created = yield* service.create({
        sessionID: "global",
        title: "Dependent form",
        fields: [
          { key: "a", type: "boolean" },
          { key: "b", type: "boolean" },
          {
            key: "x",
            type: "string",
            required: true,
            when: [
              { key: "a", op: "eq", value: true },
              { key: "b", op: "eq", value: true },
            ],
          },
          { key: "z", type: "string", required: true, when: [] },
        ],
      })

      const missingX = yield* service.reply({ id: created.id, answer: { a: true, b: true, z: "ok" } }).pipe(Effect.flip)
      expect(missingX).toEqual(
        new Form.InvalidAnswerError({ id: created.id, message: "Missing required form field: x" }),
      )

      const inactiveX = yield* service
        .reply({ id: created.id, answer: { a: true, b: false, x: "nope", z: "ok" } })
        .pipe(Effect.flip)
      expect(inactiveX).toEqual(new Form.InvalidAnswerError({ id: created.id, message: "Form field is not active: x" }))

      const missingZ = yield* service.reply({ id: created.id, answer: { a: true, b: false } }).pipe(Effect.flip)
      expect(missingZ).toEqual(
        new Form.InvalidAnswerError({ id: created.id, message: "Missing required form field: z" }),
      )

      yield* service.reply({ id: created.id, answer: { a: true, b: false, z: "ok" } })
      expect(yield* service.state(created.id)).toEqual({ status: "answered", answer: { a: true, b: false, z: "ok" } })
    }),
  )

  it.effect("evaluates neq against multiselect answers as non-inclusion", () =>
    Effect.gen(function* () {
      const service = yield* Form.Service
      const options = [
        { value: "go", label: "Go" },
        { value: "ts", label: "TypeScript" },
      ]
      const created = yield* service.create({
        sessionID: "global",
        title: "Selection form",
        fields: [
          { key: "langs", type: "multiselect", options },
          { key: "note", type: "string", required: true, when: [{ key: "langs", op: "neq", value: "go" }] },
        ],
      })

      const missing = yield* service.reply({ id: created.id, answer: { langs: ["ts"] } }).pipe(Effect.flip)
      expect(missing).toEqual(
        new Form.InvalidAnswerError({ id: created.id, message: "Missing required form field: note" }),
      )

      // an answered-but-empty multiselect also satisfies neq
      const missingEmpty = yield* service.reply({ id: created.id, answer: { langs: [] } }).pipe(Effect.flip)
      expect(missingEmpty).toEqual(
        new Form.InvalidAnswerError({ id: created.id, message: "Missing required form field: note" }),
      )

      const inactive = yield* service.reply({ id: created.id, answer: { langs: ["go"], note: "x" } }).pipe(Effect.flip)
      expect(inactive).toEqual(
        new Form.InvalidAnswerError({ id: created.id, message: "Form field is not active: note" }),
      )

      yield* service.reply({ id: created.id, answer: { langs: ["go"] } })
      expect(yield* service.state(created.id)).toEqual({ status: "answered", answer: { langs: ["go"] } })
    }),
  )

  it.effect("treats unanswered when references as false and cascades inactivity", () =>
    Effect.gen(function* () {
      const service = yield* Form.Service
      const created = yield* service.create({
        sessionID: "global",
        title: "Cascading form",
        fields: [
          { key: "a", type: "boolean" },
          { key: "b", type: "string", when: [{ key: "a", op: "eq", value: true }] },
          // neq also fails against an unanswered reference, and hiding b cascades here through
          // the reject-inactive-answers rule: b can never be answered while a is false.
          { key: "c", type: "string", required: true, when: [{ key: "b", op: "neq", value: "x" }] },
        ],
      })

      const inactive = yield* service.reply({ id: created.id, answer: { a: false, b: "yes" } }).pipe(Effect.flip)
      expect(inactive).toEqual(new Form.InvalidAnswerError({ id: created.id, message: "Form field is not active: b" }))

      yield* service.reply({ id: created.id, answer: { a: false } })
      expect(yield* service.state(created.id)).toEqual({ status: "answered", answer: { a: false } })
    }),
  )

  it.effect("rejects invalid when definitions at creation", () =>
    Effect.gen(function* () {
      const service = yield* Form.Service
      const flipCreate = (fields: Form.CreateInput["fields"]) =>
        service.create({ sessionID: "global", title: "Invalid form", fields }).pipe(Effect.flip)

      expect(
        yield* flipCreate([{ key: "b", type: "string", when: [{ key: "missing", op: "eq", value: "x" }] }]),
      ).toEqual(
        new Form.InvalidFormError({ message: "Form field condition must reference an earlier field: b -> missing" }),
      )

      expect(
        yield* flipCreate([
          { key: "a", type: "string" },
          { key: "a", type: "string" },
        ]),
      ).toEqual(new Form.InvalidFormError({ message: "Duplicate form field key: a" }))

      expect(
        yield* flipCreate([
          { key: "a", type: "external", url: "https://example.com" },
          { key: "a", type: "string" },
        ]),
      ).toEqual(new Form.InvalidFormError({ message: "Duplicate form field key: a" }))

      expect(
        yield* flipCreate([
          { key: "a", type: "boolean" },
          { key: "b", type: "string", when: [{ key: "a", op: "eq", value: "yes" }] },
        ]),
      ).toEqual(new Form.InvalidFormError({ message: "Form field condition value must be a boolean: b -> a" }))

      expect(
        yield* flipCreate([
          { key: "a", type: "string", options: [{ value: "x", label: "X" }] },
          { key: "b", type: "string", when: [{ key: "a", op: "eq", value: "y" }] },
        ]),
      ).toEqual(
        new Form.InvalidFormError({
          message: "Form field condition value must be one of the field's options: b -> a",
        }),
      )
    }),
  )

  it.effect("requires external field acknowledgements", () =>
    Effect.gen(function* () {
      const service = yield* Form.Service
      const created = yield* service.create({
        sessionID: "global",
        title: "External setup",
        fields: [
          { key: "authorization", type: "external", url: "https://example.com/setup", title: "Open setup" },
          { key: "name", type: "string", required: true },
        ],
      })

      const invalidAnswers: ReadonlyArray<Form.Answer> = [
        { name: "Ava" },
        { authorization: false, name: "Ava" },
        { authorization: "yes", name: "Ava" },
      ]
      for (const answer of invalidAnswers) {
        expect(yield* service.reply({ id: created.id, answer }).pipe(Effect.flip)).toEqual(
          new Form.InvalidAnswerError({
            id: created.id,
            message: "External form field must be acknowledged: authorization",
          }),
        )
      }

      yield* service.reply({ id: created.id, answer: { authorization: true, name: "Ava" } })
      expect(yield* service.state(created.id)).toEqual({
        status: "answered",
        answer: { authorization: true, name: "Ava" },
      })
    }),
  )

  it.effect("cleans up created forms when event publication fails", () =>
    Effect.gen(function* () {
      const service = yield* Form.Service
      const bus = yield* Bus.Service
      const unsubscribe = yield* bus.listen((event) =>
        event.type === Form.Event.Created.type ? Effect.die("create listener failed") : Effect.void,
      )
      yield* Effect.addFinalizer(() => unsubscribe)

      expect(Exit.isFailure(yield* Effect.exit(service.create(input)))).toBe(true)
      expect(yield* service.get(formID).pipe(Effect.flip)).toEqual(new Form.NotFoundError({ id: formID }))

      yield* unsubscribe
      expect(yield* service.create(input)).toMatchObject({ id: formID })
    }),
  )

  it.effect("keeps forms pending when reply event publication fails", () =>
    Effect.gen(function* () {
      const service = yield* Form.Service
      const bus = yield* Bus.Service
      yield* service.create(input)
      const unsubscribe = yield* bus.listen((event) =>
        event.type === Form.Event.Replied.type ? Effect.die("reply listener failed") : Effect.void,
      )
      yield* Effect.addFinalizer(() => unsubscribe)

      expect(Exit.isFailure(yield* Effect.exit(service.reply({ id: formID, answer: { name: "Ava" } })))).toBe(true)
      expect(yield* service.state(formID)).toEqual({ status: "pending" })

      yield* unsubscribe
      yield* service.reply({ id: formID, answer: { name: "Ava" } })
      expect(yield* service.state(formID)).toEqual({ status: "answered", answer: { name: "Ava" } })
    }),
  )

  it.effect("accepts a read-only field only when it is omitted or unchanged", () =>
    Effect.sync(() => {
      const fields = [
        { key: "repo", type: "string", required: true, readOnly: true, default: "opencode" },
        { key: "labels", type: "multiselect", readOnly: true, options: [], custom: true, default: ["a", "b"] },
        { key: "unset", type: "number", readOnly: true },
      ] satisfies ReadonlyArray<Form.Field>

      expect(Form.validateAnswer(fields, {})).toBeUndefined()
      expect(Form.validateAnswer(fields, { repo: "opencode", labels: ["a", "b"] })).toBeUndefined()
      expect(Form.validateAnswer(fields, { repo: "other" })).toBe("Read-only form field cannot be modified: repo")
      expect(Form.validateAnswer(fields, { labels: ["a"] })).toBe("Read-only form field cannot be modified: labels")
      expect(Form.validateAnswer(fields, { unset: 1 })).toBe("Read-only form field cannot be modified: unset")
    }),
  )

  it.effect("accepts a read-only table only when it is omitted or unchanged", () =>
    Effect.sync(() => {
      const fields = [{ ...table, required: true, removable: true, readOnly: true }] satisfies ReadonlyArray<Form.Field>
      const error = "Read-only form field cannot be modified: files"

      expect(Form.validateAnswer(fields, {})).toBeUndefined()
      expect(Form.validateAnswer(fields, { files: structuredClone(table.rows) })).toBeUndefined()
      expect(Form.validateAnswer(fields, { files: [first] })).toBe(error)
      expect(Form.validateAnswer(fields, { files: [{ ...first, cells: { ...first.cells, lines: 4 } }, second] })).toBe(
        error,
      )
    }),
  )

  it.effect("limits which table rows an answer may keep", () =>
    Effect.sync(() => {
      const fixed = [table] satisfies ReadonlyArray<Form.Field>
      const removable = [{ ...table, removable: true }] satisfies ReadonlyArray<Form.Field>

      expect(Form.validateAnswer(fixed, { files: [first, second] })).toBeUndefined()
      expect(Form.validateAnswer(fixed, { files: [first] })).toBe("Form table row cannot be removed: files -> r2")
      expect(Form.validateAnswer(removable, { files: [second] })).toBeUndefined()
      expect(Form.validateAnswer(removable, { files: [] })).toBeUndefined()
      expect(Form.validateAnswer([{ ...table, removable: true, required: true }], { files: [] })).toBe(
        "Missing required form field: files",
      )
      expect(Form.validateAnswer(removable, { files: [first, { ...first, id: "r3" }] })).toBe(
        "Unknown form table row: files -> r3",
      )
      expect(Form.validateAnswer(removable, { files: [first, first] })).toBe("Duplicate form table row: files -> r1")
      expect(Form.validateAnswer(removable, { files: ["r1"] })).toBe("Expected table rows for form field: files")
      expect(Form.validateAnswer(removable, { files: "r1" })).toBe("Expected table rows for form field: files")
      expect(Form.validateAnswer([{ ...table, required: true }], {})).toBe("Missing required form field: files")
    }),
  )

  it.effect("validates each cell of a kept table row by its column", () =>
    Effect.sync(() => {
      const edit = (cells: Form.TableRow["cells"]) =>
        Form.validateAnswer([table], { files: [first, { id: "r2", cells }] })

      expect(edit({ path: "b.ts", lines: 7, note: "new" })).toBeUndefined()
      // `note` is optional and may be cleared; `lines` may not.
      expect(edit({ path: "b.ts", lines: 7 })).toBeUndefined()
      expect(edit({ path: "b.ts" })).toBe("Missing required form field: files.lines")
      expect(edit({ path: "b.ts", lines: 0 })).toBe("Form field is too small: files.lines")
      expect(edit({ path: "b.ts", lines: "7" })).toBe("Expected number for form field: files.lines")
      expect(edit({ path: "b.ts", lines: 7, extra: true })).toBe("Unknown form table column: files.extra")
      expect(edit({ path: "c.ts", lines: 7 })).toBe("Read-only form field cannot be modified: files.path")
      expect(edit({ lines: 7 })).toBe("Read-only form field cannot be modified: files.path")
      // `owner` is read-only and was proposed empty, so it stays empty even though it is required.
      expect(edit({ path: "b.ts", lines: 7, owner: "ava" })).toBe(
        "Read-only form field cannot be modified: files.owner",
      )
    }),
  )

  it.effect("rejects malformed table rows without throwing", () =>
    Effect.sync(() => {
      const malformed: ReadonlyArray<unknown> = [
        [null],
        [undefined],
        new Array(1),
        [["r1"]],
        [{ id: "r1" }],
        [{ id: 1, cells: {} }],
        [{ id: "r1", cells: 5 }],
        [{ id: "r1", cells: null }],
        [{ id: "r1", cells: [] }],
        [{ id: "r1", cells: new Map() }],
        [{ ...first, note: "extra" }],
        [{ id: "r1", cells: { ...first.cells, note: null } }],
        [{ id: "r1", cells: { ...first.cells, note: { nested: true } } }],
      ]
      for (const files of malformed) {
        expect(Form.validateAnswer([{ ...table, removable: true }], { files: files as Form.Answer[string] })).toBe(
          "Expected table rows for form field: files",
        )
      }
    }),
  )

  it.effect("evaluates conditions against read-only fields left out of the answer", () =>
    Effect.sync(() => {
      const fields = [
        { key: "gate", type: "boolean", default: false },
        { key: "env", type: "string", readOnly: true, default: "production" },
        { key: "reason", type: "string", required: true, when: [{ key: "env", op: "eq", value: "production" }] },
        { key: "skip", type: "string", when: [{ key: "env", op: "neq", value: "production" }] },
      ] satisfies ReadonlyArray<Form.Field>

      expect(Form.validateFields(fields)).toBeUndefined()
      expect(Form.validateAnswer(fields, {})).toBe("Missing required form field: reason")
      expect(Form.validateAnswer(fields, { env: "production" })).toBe("Missing required form field: reason")
      expect(Form.validateAnswer(fields, { reason: "release" })).toBeUndefined()
      expect(Form.validateAnswer(fields, { reason: "release", skip: "x" })).toBe("Form field is not active: skip")

      // The default of a read-only field that is itself inactive does not count.
      const [gate, env, reason] = fields
      const cascading = [
        gate,
        { ...env, when: [{ key: "gate", op: "eq", value: true }] },
        reason,
      ] satisfies ReadonlyArray<Form.Field>
      expect(Form.validateAnswer(cascading, { gate: false })).toBeUndefined()
      expect(Form.validateAnswer(cascading, { gate: true })).toBe("Missing required form field: reason")
      // An editable default is only a suggestion, so leaving the field out still means unanswered.
      expect(Form.validateAnswer([{ ...env, readOnly: false }, reason], {})).toBeUndefined()
    }),
  )

  it.effect("rejects invalid read-only defaults at creation", () =>
    Effect.gen(function* () {
      const service = yield* Form.Service
      const error = yield* service
        .create({
          sessionID: "global",
          title: "Invalid default",
          fields: [{ key: "n", type: "integer", readOnly: true, default: 1.5 }],
        })
        .pipe(Effect.flip)
      expect(error).toEqual(new Form.InvalidFormError({ message: "Expected integer for form field: n" }))
      expect(Form.validateFields([{ key: "n", type: "integer", readOnly: true, default: 1 }])).toBeUndefined()
      expect(Form.validateFields([{ key: "n", type: "integer", readOnly: true }])).toBeUndefined()
    }),
  )

  it.effect("rejects invalid table definitions at creation", () =>
    Effect.gen(function* () {
      const service = yield* Form.Service
      const message = (...fields: Form.Fields) =>
        service.create({ sessionID: "global", title: "Invalid table", fields }).pipe(
          Effect.flip,
          Effect.map((error) => error.message),
        )
      const path = { key: "path", type: "string" } satisfies Form.TableColumn

      expect(yield* message({ ...table, columns: [path, path], rows: [] })).toBe(
        "Duplicate form table column: files.path",
      )
      expect(
        yield* message({
          ...table,
          columns: [path, { key: "note", type: "string", when: [{ key: "path", op: "eq", value: "a.ts" }] }],
          rows: [],
        }),
      ).toBe("Form table column cannot have a condition: files.note")
      expect(yield* message({ ...table, rows: [first, first] })).toBe("Duplicate form table row: files -> r1")
      expect(yield* message({ ...table, rows: [{ id: "r1", cells: { extra: 1 } }] })).toBe(
        "Unknown form table column: files.extra",
      )
      expect(yield* message({ ...table, rows: [{ id: "r1", cells: { lines: 0.5 } }] })).toBe(
        "Expected integer for form field: files.lines",
      )
      expect(
        yield* message(table, { key: "why", type: "string", when: [{ key: "files", op: "eq", value: "r1" }] }),
      ).toBe("Form field condition cannot reference a table: why -> files")
      expect(
        yield* message({ key: "ok", type: "boolean" }, { ...table, when: [{ key: "ok", op: "eq", value: true }] }),
      ).toBe("Form table cannot have a condition: files")
    }),
  )

  it.effect("settles a table form with the edited rows", () =>
    Effect.gen(function* () {
      const service = yield* Form.Service
      const created = yield* service.create({
        sessionID: "global",
        title: "Review files",
        fields: [{ ...table, removable: true }],
      })
      const answer = { files: [{ id: "r2", cells: { path: "b.ts", lines: 9 } }] }

      yield* service.reply({ id: created.id, answer })
      expect(yield* service.state(created.id)).toEqual({ status: "answered", answer })
    }),
  )

  it.effect("waits for a pending form and returns a settled one at once", () =>
    Effect.gen(function* () {
      const service = yield* Form.Service
      yield* service.create(input)
      const waiting = yield* service.wait(formID).pipe(Effect.forkChild({ startImmediately: true }))
      expect(waiting.pollUnsafe()).toBeUndefined()

      yield* service.reply({ id: formID, answer: { name: "Ava" } })

      const answered = { status: "answered", answer: { name: "Ava" } } as const
      expect(yield* Fiber.join(waiting)).toEqual(answered)
      expect(yield* service.wait(formID)).toEqual(answered)
    }),
  )

  it.effect("keeps a form pending when its wait is interrupted", () =>
    Effect.gen(function* () {
      const service = yield* Form.Service
      yield* service.create(input)
      const waiting = yield* service.wait(formID).pipe(Effect.forkChild({ startImmediately: true }))

      yield* Fiber.interrupt(waiting)
      expect(yield* service.state(formID)).toEqual({ status: "pending" })

      const attached = yield* service.wait(formID).pipe(Effect.forkChild({ startImmediately: true }))
      yield* service.cancel(formID)
      expect(yield* Fiber.join(attached)).toEqual({ status: "cancelled" })
    }),
  )

  it.effect("fails to wait for an unknown form", () =>
    Effect.gen(function* () {
      const service = yield* Form.Service
      expect(yield* service.wait(formID).pipe(Effect.flip)).toEqual(new Form.NotFoundError({ id: formID }))
    }),
  )
})
