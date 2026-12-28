import { expect, test } from "bun:test"
import { Form } from "@opencode/core/form"
import { PermissionEdit } from "@opencode/core/permission/edit"

test("maps scalar constraints and defaults in schema order, including absent required fields", () => {
  const properties = {
    contact: {
      type: "string",
      title: "Contact",
      description: "Owner",
      format: "email",
      minLength: 2,
      maxLength: 50,
      pattern: "@",
    },
    absent: { type: "string" },
    priority: { type: "string", enum: ["low", "high"] },
    count: { type: "integer", minimum: 1, maximum: 5 },
    ratio: { type: "number", minimum: 0, maximum: 1 },
    notify: { type: "boolean" },
    missing: { type: "string" },
  }
  const fields = PermissionEdit.fields(
    { type: "object", properties, required: ["missing", "count"] },
    { notify: false, ratio: 0.5, count: 3, priority: "high", contact: "a@b.co" },
  )
  expect(fields.map((field) => field.key)).toEqual(["contact", "priority", "count", "ratio", "notify", "missing"])
  expect(fields[0]).toMatchObject({ ...properties.contact, default: "a@b.co", required: false })
  expect(fields[1]).toMatchObject({
    type: "string",
    custom: false,
    options: [
      { label: "low", value: "low" },
      { label: "high", value: "high" },
    ],
    default: "high",
  })
  expect(fields[2]).toMatchObject({ ...properties.count, title: "count", required: true, default: 3 })
  expect(fields[3]).toMatchObject({ ...properties.ratio, default: 0.5 })
  expect(fields[4]).toMatchObject({ type: "boolean", default: false })
  expect(fields[5]).toMatchObject({ required: true, type: "string" })
})

test("maps supported formats and ignores unknown formats", () => {
  const cases = [
    ["uri", "https://opencode.ai", "uri"],
    ["date", "2026-12-27", "date"],
    ["date-time", "2026-12-27T12:00:00Z", "date-time"],
    ["email", "dev@opencode.ai", "email"],
    ["uuid", "text", undefined],
  ] as const
  for (const [format, value, expected] of cases) {
    const fields = PermissionEdit.fields(
      { type: "object", properties: { value: { type: "string", format } } },
      { value },
    )
    expect(fields[0]).toMatchObject({ format: expected })
  }
})

test("maps both closed multiselect shapes and compares selections by value", () => {
  const properties = {
    labels: { type: "array", items: { type: "string", enum: ["x", "y"] }, minItems: 1, maxItems: 2 },
    tags: { type: "array", items: { anyOf: [{ const: "a", title: "Alpha" }] } },
  }
  const fields = PermissionEdit.fields({ type: "object", properties }, { labels: ["x"], tags: ["a"] })
  expect(fields[0]).toMatchObject({
    type: "multiselect",
    custom: false,
    default: ["x"],
    minItems: 1,
    maxItems: 2,
    options: [
      { value: "x", label: "x" },
      { value: "y", label: "y" },
    ],
  })
  expect(fields[1]).toMatchObject({ type: "multiselect", custom: false, options: [{ value: "a", label: "Alpha" }] })
  expect(PermissionEdit.changed(fields, { labels: ["x"], tags: ["a"] })).toEqual({})
  expect(PermissionEdit.changed(fields, { labels: ["y"] })).toEqual({ labels: ["y"], tags: null })
})

test("unwraps nullable types only for non-null values", () => {
  const properties = {
    name: { type: ["string", "null"] },
    count: { anyOf: [{ type: "null" }, { type: "integer", minimum: 0 }] },
  }
  const schema = { type: "object", properties, required: ["name", "count"] }
  expect(PermissionEdit.fields(schema, { name: "test", count: 0 })).toMatchObject([
    { type: "string", default: "test" },
    { type: "integer", minimum: 0, default: 0 },
  ])
  expect(PermissionEdit.fields(schema, { name: null, count: null })).toEqual([])
  expect(PermissionEdit.fields(schema, {})).toEqual([])
})

test("offers nothing when no argument is editable", () => {
  const properties = {
    ref: { type: "string", $ref: "#/ref" },
    constant: { type: "string", const: "x" },
    any: { anyOf: [{ type: "string" }, { type: "boolean" }] },
    one: { type: "string", oneOf: [] },
    all: { type: "string", allOf: [] },
    nested: { type: "object" },
    free: { type: "array", items: { type: "string" } },
    mixed: { type: "array", items: { enum: ["x", 1] } },
    fraction: { type: "integer" },
    flag: { type: "boolean" },
    badString: { type: "string" },
    badArray: { type: "array", items: { enum: ["a"] } },
  }
  expect(
    PermissionEdit.fields(
      { type: "object", properties },
      {
        ref: "x",
        constant: "x",
        any: "x",
        one: "x",
        all: "x",
        nested: {},
        free: ["x"],
        mixed: ["x"],
        fraction: 1.5,
        flag: "true",
        badString: 42,
        badArray: [1],
      },
    ),
  ).toEqual([])
})

test("caps editable fields at 12 and falls back to no fields on malformed input or exceptions", () => {
  const keys = Array.from({ length: 15 }, (_, index) => "key" + index)
  const properties = Object.fromEntries(keys.map((key) => [key, { type: "boolean" }]))
  const schema = { type: "object", properties, required: keys }
  expect(PermissionEdit.fields(schema, {}).map((field) => field.key)).toEqual(keys.slice(0, 12))
  for (const input of [null, [], "x", new Date()]) expect(PermissionEdit.fields(schema, input)).toEqual([])
  expect(PermissionEdit.fields({ ...schema, type: "array" }, {})).toEqual([])
  expect(PermissionEdit.fields({ ...schema, properties: [] }, {})).toEqual([])
  expect(
    PermissionEdit.fields(schema, {
      get key2() {
        throw new Error("unreadable")
      },
    }),
  ).toEqual([])
})

test("applies only editable values, reports removals as null and leaves the proposal intact", () => {
  const input = { name: "api", message: "optional", label: "remove", nested: { id: 5 } }
  const fields = PermissionEdit.fields(
    {
      type: "object",
      properties: { name: { type: "string" }, message: { type: "string" }, label: { type: "string" } },
      required: ["name"],
    },
    input,
  )
  const answer = { name: "new", message: "", nested: "ignored" }
  expect(PermissionEdit.apply(input, fields, answer)).toEqual({ name: "new", nested: { id: 5 } })
  expect(PermissionEdit.changed(fields, answer)).toEqual({ name: "new", message: null, label: null })
  expect(input).toEqual({ name: "api", message: "optional", label: "remove", nested: { id: 5 } })
})

test("annotates model content without losing structured output or metadata", () => {
  const input = { count: 1 }
  const text =
    'The user edited this tool call before approving it. It ran with these arguments instead of yours: {"count":1}'
  expect(PermissionEdit.notice(input)).toBe(text)
  const output = { ok: true }
  expect(PermissionEdit.annotate({ output, metadata: { key: "value" } }, input)).toEqual({
    output,
    metadata: { key: "value", edited: { input }, note: text },
    content: [
      { type: "text", text },
      { type: "text", text: '{"ok":true}' },
    ],
  })
  expect(PermissionEdit.annotate({ content: "done" }, input).content).toEqual([
    { type: "text", text },
    { type: "text", text: "done" },
  ])
})

test("preserves optional empty-string defaults when untouched and removes only when omitted", () => {
  const input = { prefix: "", keep: "ok" }
  const fields = PermissionEdit.fields(
    { type: "object", properties: { prefix: { type: "string" }, keep: { type: "string" } } },
    input,
  )
  expect(PermissionEdit.changed(fields, { prefix: "", keep: "ok" })).toEqual({})
  expect(PermissionEdit.apply(input, fields, { prefix: "", keep: "ok" })).toEqual({ prefix: "", keep: "ok" })
  expect(PermissionEdit.changed(fields, { keep: "ok" })).toEqual({ prefix: null })
  expect(PermissionEdit.apply(input, fields, { keep: "ok" })).toEqual({ keep: "ok" })
  expect(PermissionEdit.changed(fields, { prefix: "v2", keep: "ok" })).toEqual({ prefix: "v2" })
  expect(PermissionEdit.apply(input, fields, { prefix: "v2", keep: "ok" })).toEqual({ prefix: "v2", keep: "ok" })
})

test("skips forbidden keys and previews unsupported constraints and invalid proposed defaults", () => {
  const properties = {
    ["__proto__"]: { type: "string" },
    constructor: { type: "string" },
    prototype: { type: "string" },
    emptyRequired: { type: "string" },
    numEnum: { type: "integer", enum: [1, 2] },
    boolEnum: { type: "boolean", enum: [true] },
    negated: { type: "string", not: { const: "bad" } },
    exclusive: { type: "number", exclusiveMinimum: 0 },
    exclusiveMax: { type: "number", exclusiveMaximum: 10 },
    stepped: { type: "integer", multipleOf: 2 },
    valid: { type: "string", minLength: 2 },
  }
  const fields = PermissionEdit.fields(
    { type: "object", properties, required: ["emptyRequired", "valid"] },
    {
      constructor: "a",
      prototype: "b",
      emptyRequired: "",
      numEnum: 1,
      boolEnum: true,
      negated: "ok",
      exclusive: 1,
      exclusiveMax: 5,
      stepped: 4,
      valid: "hello",
    },
  )
  const readOnly = ["emptyRequired", "numEnum", "boolEnum", "negated", "exclusive", "exclusiveMax", "stepped"]
  expect(fields.map((field) => field.key)).toEqual([...readOnly, "valid"])
  expect(fields.filter((field) => "readOnly" in field && field.readOnly).map((field) => field.key)).toEqual(readOnly)
})

test("previews arguments it cannot edit and never changes them", () => {
  const input = {
    labels: ["a\nb", "c"],
    title: "old",
    target: { repo: "x".repeat(300) },
    mode: "strict",
    undeclared: 1,
  }
  const fields = PermissionEdit.fields(
    {
      type: "object",
      properties: {
        labels: { type: "array", title: "Labels", description: "Free-form", items: { type: "string" } },
        title: { type: "string" },
        target: { $ref: "#/target" },
        mode: { type: "string", const: "strict" },
        absent: { type: "object" },
      },
      required: ["title", "absent"],
    },
    input,
  )
  expect(fields).toMatchObject([
    {
      key: "labels",
      type: "string",
      title: "Labels",
      description: "Free-form",
      readOnly: true,
      default: '["a\\nb","c"]',
    },
    { key: "title", type: "string", default: "old" },
    { key: "target", readOnly: true, default: '{"repo":"' + "x".repeat(191) + "…" },
    { key: "mode", readOnly: true, default: '"strict"' },
    { key: "undeclared", readOnly: true, default: "1" },
  ])
  expect(fields[1]).not.toHaveProperty("readOnly")
  expect(Form.validateFields(fields)).toBeUndefined()
  const answers: Form.Answer[] = [{ title: "new" }, { title: "new", mode: '"strict"' }]
  for (const answer of answers) {
    expect(Form.validateAnswer(fields, answer)).toBeUndefined()
    expect(PermissionEdit.apply(input, fields, answer)).toEqual({ ...input, title: "new" })
    expect(PermissionEdit.changed(fields, answer)).toEqual({ title: "new" })
  }
})

test("keeps every editable argument before previews at the field limit", () => {
  const previews = Array.from({ length: 12 }, (_, index) => "object" + index)
  const properties = {
    ...Object.fromEntries(previews.map((key) => [key, { type: "object" }])),
    first: { type: "string" },
    last: { type: "string" },
  }
  const input = { ...Object.fromEntries(previews.map((key) => [key, {}])), first: "a", last: "b" }
  expect(PermissionEdit.fields({ type: "object", properties }, input).map((field) => field.key)).toEqual([
    ...previews.slice(0, 10),
    "first",
    "last",
  ])
})
