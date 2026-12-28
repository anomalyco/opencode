import { expect, test } from "bun:test"
import type { FormField, FormValue } from "@opencode/client"
import {
  formCustom,
  formCellKey,
  formDisplayValue,
  formEditable,
  formInitialValues,
  formLabel,
  formRowKey,
  formRows,
  formSelected,
  formSetMultiselectCustom,
  formTableChanges,
  formTableProblem,
  formTableRows,
  formTableValues,
  formTextual,
  formToggleMultiselect,
  formValidateValue,
  isFormAnswerField,
} from "../../src/util/form"
import type { FormAnswerField, FormTableField } from "../../src/util/form"

const option = {
  key: "choice",
  type: "string",
  options: [{ value: "one", label: "One" }],
  custom: true,
} satisfies FormField
const selection = {
  key: "tags",
  type: "multiselect",
  options: [
    { value: "one", label: "One" },
    { value: "two", label: "Two" },
  ],
  custom: true,
} satisfies FormAnswerField

test("initializes configured and custom defaults", () => {
  expect(
    formInitialValues([
      { key: "mode", type: "string", options: [{ value: "fast", label: "Fast" }], default: "fast" },
      { ...option, key: "note", default: "detailed" },
      { ...option, key: "configured", default: "one" },
      { key: "count", type: "number", default: 0 },
      { key: "authorize", type: "external", url: "https://example.com" },
    ]),
  ).toEqual({
    answers: { mode: "fast", note: "detailed", configured: "one", count: 0 },
    custom: { note: "detailed" },
  })
})

test("validates every supported field constraint", () => {
  const validate = (field: FormAnswerField, value: FormValue | undefined, error: string | undefined) =>
    expect(formValidateValue(field, value)).toBe(error)
  const string = (extra: Partial<Extract<FormAnswerField, { type: "string" }>> = {}) =>
    ({ key: "value", type: "string", ...extra }) satisfies FormAnswerField
  const multi = (extra: Partial<Extract<FormAnswerField, { type: "multiselect" }>> = {}) =>
    ({ key: "value", type: "multiselect", options: [], ...extra }) satisfies FormAnswerField

  validate(string({ required: true }), undefined, "Answer required")
  validate(multi({ required: true }), [], "Select at least one option")
  validate(string(), true, "Expected text")
  validate(string({ minLength: 3 }), "ab", "Must be at least 3 characters")
  validate(string({ maxLength: 2 }), "abc", "Must be at most 2 characters")
  validate(string({ pattern: "^a+$" }), "bbb", "Must match pattern: ^a+$")
  validate(string({ pattern: "[" }), "value", "Invalid pattern: [")
  validate(string({ format: "email" }), "invalid", "Expected an email address")
  validate(string({ format: "uri" }), "not a URL", "Expected a URL")
  validate(string({ format: "date" }), "2025-02-29", "Expected a date (YYYY-MM-DD)")
  validate(string({ format: "date-time" }), "not a date", "Expected a date and time")
  validate(string({ options: [{ value: "yes", label: "Yes" }] }), "no", "Select an available option")
  validate({ key: "value", type: "number" }, Number.NaN, "Expected a number")
  validate({ key: "value", type: "integer" }, 1.5, "Expected an integer")
  validate({ key: "value", type: "number", minimum: 2 }, 1, "Must be at least 2")
  validate({ key: "value", type: "number", maximum: 2 }, 3, "Must be at most 2")
  validate({ key: "value", type: "boolean" }, "yes", "Expected yes or no")
  validate(multi(), "yes", "Expected selections")
  validate(multi({ minItems: 2 }), ["one"], "Select at least 2")
  validate(multi({ maxItems: 1 }), ["one", "two"], "Select at most 1")
  validate(multi({ options: [{ value: "one", label: "One" }] }), ["two"], "Select only available options")
  validate(multi({ custom: true }), ["custom"], undefined)
})

test("shares field classification, rows, selection, and display", () => {
  const text = { key: "name", type: "string", title: "Name" } satisfies FormField
  const external = { key: "authorize", type: "external", url: "https://example.com" } satisfies FormField
  expect([isFormAnswerField(text), isFormAnswerField(external)]).toEqual([true, false])
  expect([formLabel(text), formLabel(external)]).toEqual(["Name", "https://example.com"])
  expect([formTextual(text), formTextual(option), formCustom(option)]).toEqual([true, false, true])
  expect(formRows({ key: "value", type: "boolean" })).toEqual([
    { value: true, label: "Yes" },
    { value: false, label: "No" },
  ])
  expect(formRows({ ...option, options: [{ value: "one", label: "One", description: "First" }] })).toEqual([
    { value: "one", label: "One", description: "First" },
  ])
  expect(formRows({ key: "value", type: "number" })).toEqual([])
  expect([
    formSelected(selection, "two"),
    formSelected(selection, "custom"),
    formSelected(selection, undefined),
  ]).toEqual([1, 2, 0])
  expect(formDisplayValue(selection, ["one", "custom"], "(none)")).toBe("One, custom")
  expect([formDisplayValue(selection, [], ""), formDisplayValue(selection, [], "(none)")]).toEqual(["", "(none)"])
})

test("updates multiselects without mutating their source", () => {
  const source = ["one", "custom"]
  expect(formToggleMultiselect(source, "one")).toEqual(["custom"])
  expect(formToggleMultiselect(source, "two")).toEqual(["one", "custom", "two"])
  expect(formSetMultiselectCustom(source, "custom", "replacement")).toEqual(["one", "replacement"])
  expect(source).toEqual(["one", "custom"])
})

const table: FormTableField = {
  key: "files",
  type: "table",
  required: true,
  removable: true,
  columns: [
    { key: "path", type: "string", title: "Path", readOnly: true },
    { key: "mode", type: "string", title: "Mode", required: true, minLength: 2 },
    { key: "size", type: "integer", title: "Size" },
  ],
  rows: [
    { id: "a", cells: { path: "a.ts", mode: "add", size: 0 } },
    { id: "b", cells: { path: "b.ts", mode: "" } },
  ],
}

test("initializes custom cells with their own text", () => {
  const custom: FormTableField = {
    ...table,
    columns: [{ ...option, key: "mode" }],
    rows: ["one", "own", ""].map((mode, index) => ({ id: String(index), cells: { mode } })),
  }
  expect(formInitialValues([custom])).toEqual({
    answers: {},
    custom: { [formCellKey(custom, "1", "mode")]: "own", [formCellKey(custom, "2", "mode")]: "" },
  })
})

test("reads a table's rows and changes back from its cells", () => {
  const values = formTableValues([table])
  expect(formTableRows(table, values)).toEqual(table.rows)
  expect(formTableChanges(table, table.rows)).toEqual([])

  const mode = formCellKey(table, "a", "mode")
  const rows = formTableRows(table, { ...values, [mode]: "edit", [formRowKey(table, "b")]: false })
  expect(rows).toEqual([{ id: "a", cells: { path: "a.ts", mode: "edit", size: 0 } }])
  expect(formTableChanges(table, rows)).toEqual([
    { type: "edited", key: mode, row: table.rows[0]!, column: table.columns[1]!, before: "add", after: "edit" },
    { type: "removed", key: formRowKey(table, "b"), row: table.rows[1]! },
  ])
  // An emptied cell is the same as one that was empty.
  expect(
    formTableChanges(table, formTableRows(table, { ...values, [formCellKey(table, "b", "mode")]: undefined })),
  ).toEqual([])
})

test("checks a table's rows and the cells that can change", () => {
  expect(formTableProblem(table, table.rows)).toEqual({ row: table.rows[1]!, message: "Mode: Answer required" })
  expect(formTableProblem(table, [table.rows[0]!])).toBeUndefined()
  expect(formTableProblem(table, [])).toEqual({ message: "Keep at least one row" })
  expect(formTableProblem({ ...table, removable: false }, [table.rows[0]!])).toEqual({
    message: "Rows cannot be removed",
  })
  expect(formTableProblem({ ...table, readOnly: true }, table.rows)).toBeUndefined()
})

test("read-only values are neither editable nor checked", () => {
  const text = { key: "name", type: "string", minLength: 3, default: "a" } satisfies FormField
  expect([formEditable(text), formEditable({ ...text, readOnly: true })]).toEqual([true, false])
  expect(formValidateValue({ ...text, readOnly: true }, "a")).toBeUndefined()
  expect([
    formEditable(table),
    formEditable({ ...table, readOnly: true }),
    formEditable({ ...table, removable: false, columns: [table.columns[0]!] }),
  ]).toEqual([true, false, false])
})
