export * as Propose from "./propose.js"

import { Propose } from "@opencode/schema/propose"
import { Equal, Schema } from "effect"
import { Form } from "./form.js"

export const Input = Propose.Input
export type Input = Propose.Input

export const Output = Propose.Output
export type Output = Propose.Output

export const Value = Propose.Value
export type Value = Propose.Value

/** A tool the approved block may call, and what its permission does once the user approves. */
export const Action = Schema.Struct({
  tool: Schema.String,
  action: Schema.String,
  /** The uses this covers, as permission patterns; every use when left out. */
  resources: Schema.optionalKey(Schema.Array(Schema.String)),
  effect: Schema.Literals(["granted", "allowed", "asks", "denied"]),
  note: Schema.optionalKey(Schema.String),
})
export interface Action extends Schema.Schema.Type<typeof Action> {}

const EFFECTS: Record<Action["effect"], string> = {
  granted: "allowed by this approval",
  allowed: "already allowed",
  asks: "will still ask",
  denied: "denied",
}

const MESSAGE_VALUE_CHARS = 200
const MESSAGE_ROWS = 20

const ACCEPTS: Record<Propose.FieldKind, string> = {
  text: "string",
  markdown: "string",
  select: "string",
  url: "string",
  date: "string",
  "date-time": "string",
  number: "number",
  integer: "number",
  boolean: "boolean",
  multiselect: "list of strings",
}

const FORMATS = { url: "uri", date: "date", "date-time": "date-time" } as const

/** What is wrong with a proposal, worded for the script or model that wrote it. */
export function validate(input: Input) {
  const keys = Object.keys(input.data)
  if (keys.length === 0) return "data must have at least one key"
  const dotted = keys.find((key) => key.includes("."))
  if (dotted !== undefined) return `The data key "${dotted}" has a dot, which only separates a list from its column`
  const forbidden = keys.flatMap((key) => [key, ...columnKeys(input, key)]).find(isForbidden)
  if (forbidden !== undefined) return `"${forbidden}" can't be a data or column key`
  const paths = new Set(keys.flatMap((key) => [key, ...columnKeys(input, key).map((column) => `${key}.${column}`)]))
  const editable = input.editable?.find((path) => !paths.has(path))
  if (editable !== undefined) return `editable names "${editable}", which is neither a data key nor a "list.column"`
  const hint = input.fields?.find((hint) => !paths.has(hint.key))
  if (hint) return `fields names "${hint.key}", which is neither a data key nor a "list.column"`
  const repeated = input.fields?.find((hint) => hintFor(input, hint.key) !== hint)
  if (repeated) return `fields names "${repeated.key}" more than once`
  for (const key of keys) {
    const invalid = invalidValue(input, key)
    if (invalid) return invalid
  }
  // The user must be able to approve every value as proposed, so editable ones are checked too. An empty value may be
  // there for the user to fill in.
  return Form.validateFields(
    toFormFields(input).map((field) =>
      field.type === "external" || field.type === "table" || field.default === ""
        ? field
        : { ...field, readOnly: true, required: false },
    ),
  )
}

/** Compiles a proposal that passed {@link validate} to form fields, one per data key in order. */
export function toFormFields(input: Input): Form.Fields {
  const [first, ...rest] = Object.entries(input.data).map(([key, value]) => toFormField(input, key, value))
  return [first, ...rest]
}

/**
 * Plain text for clients that can't mark a value read-only, show a table or show the block: the read-only values, every
 * table, the tools the block may call, and its source.
 */
export function plainMessage(
  input: Input,
  block: { readonly actions?: ReadonlyArray<Action>; readonly source?: string } = {},
) {
  const context = Object.entries(input.data).flatMap(([key, value]) => {
    const label = hintFor(input, key)?.label ?? key
    const columns = columnKeys(input, key)
    if (columns.length > 0) {
      const rows = isRows(value) ? value : []
      if (rows.length === 0) return [`${label}: no rows`]
      const lines = rows.slice(0, MESSAGE_ROWS).map((row) => {
        const cells = columns.filter((column) => Object.hasOwn(row, column))
        return `- ${preview(cells.map((column) => `${column}=${row[column]}`).join(", "))}`
      })
      const more = rows.length > MESSAGE_ROWS ? [`- … ${rows.length - MESSAGE_ROWS} more`] : []
      return [[`${label}:`, ...lines, ...more].join("\n")]
    }
    if (isEditable(input, key)) return []
    return [`${label}: ${preview(Array.isArray(value) ? value.join(", ") : String(value))}`]
  })
  const actions = (block.actions ?? []).map((item) => {
    const uses = item.resources === undefined ? "" : `: ${item.resources.join(", ")}`
    return `- ${item.tool}${uses} (${EFFECTS[item.effect]}${item.note === undefined ? "" : `: ${item.note}`})`
  })
  return [
    ...context,
    ...(actions.length > 0 ? ["Approving runs this block. It may call:", ...actions] : []),
    ...(block.source === undefined ? [] : ["Block:", block.source]),
  ].join("\n")
}

/** The approved values, what the user changed, and a note that tells the model about it. */
export function apply(input: Input, fields: Form.Fields, answer: Form.Answer) {
  const data = Object.fromEntries(
    fields.map((field) => [
      field.key,
      approved(field, input.data[field.key], Object.hasOwn(answer, field.key) ? answer[field.key] : undefined),
    ]),
  )
  const changed = Object.entries(data).filter(([key, value]) => !Equal.equals(value, input.data[key]))
  if (changed.length === 0) return { data }
  const edited = Object.fromEntries(changed)
  return {
    data,
    edited,
    note: `The user edited the proposal "${input.title}" before approving it. Approved values that differ from yours: ${JSON.stringify(edited)}`,
  }
}

function approved(field: Form.Field, proposed: Propose.Value, value: Form.Answer[string] | undefined): Propose.Value {
  if (field.type === "external" || field.readOnly) return proposed
  if (field.type === "table") {
    // A client that can't show tables leaves them out and approves the rows listed in the message.
    if (!Array.isArray(value) || !isRows(proposed)) return proposed
    const kept = new Map(value.flatMap((row) => (typeof row === "string" ? [] : [[row.id, row.cells] as const])))
    const texts = field.columns.filter((column) => column.type === "string")
    return proposed.flatMap((row, index) => {
      const cells = kept.get(rowID(index))
      if (!cells) return []
      // A text the user cleared, or an empty one they left for what it is, comes back as empty rather than missing.
      const cleared = texts.filter((column) => Object.hasOwn(row, column.key) && !Object.hasOwn(cells, column.key))
      return [{ ...cells, ...Object.fromEntries(cleared.map((column) => [column.key, ""])) }]
    })
  }
  // Clients leave a cleared value out of the answer. Numbers and booleans are required, so they never are.
  if (value === undefined) return field.type === "multiselect" ? [] : ""
  if (typeof value !== "object") return value
  return value.flatMap((item) => (typeof item === "string" ? [item] : []))
}

function toFormField(input: Input, key: string, value: Propose.Value): Form.Field {
  const hint = hintFor(input, key)
  const editable = isEditable(input, key)
  const [first, ...rest] = columnKeys(input, key)
  if (first !== undefined) {
    const rows = isRows(value) ? value : []
    const column = (name: string): Form.TableColumn => {
      const path = `${key}.${name}`
      const cells = cellsOf(rows, name)
      const hint = hintFor(input, path)
      const editable = isEditable(input, path)
      // As for a scalar, read-only empty text is shown as it is, whatever its kind would ask of an answer.
      const kind = !editable && cells.includes("") ? "text" : kindOf(hint, cells[0])
      // A number or boolean every row has can't be cleared, or the script would find it missing.
      const required = hint?.required || (ACCEPTS[kind] !== "string" && cells.length === rows.length)
      return toScalarField({ key: name, hint, kind, required, editable })
    }
    const columns: Form.TableField["columns"] = [column(first), ...rest.map(column)]
    // An empty text its column would refuse is there for the user to fill in, so the form gets it as a missing cell.
    const unfilled = new Set(columns.filter(refusesEmpty).map((column) => column.key))
    const tableRows = rows.map((row, index) => ({
      id: rowID(index),
      cells: Object.fromEntries(Object.entries(row).filter(([name, cell]) => cell !== "" || !unfilled.has(name))),
    }))
    // Leaving the table out of an answer approves it as proposed, which must not skip a cell the user has to fill in.
    const incomplete = columns.some(
      (column) => column.required && tableRows.some((row) => !Object.hasOwn(row.cells, column.key)),
    )
    return {
      ...describe(key, hint),
      type: "table",
      columns,
      rows: tableRows,
      removable: editable,
      readOnly: !editable && columns.every((column) => column.readOnly),
      ...((editable && hint?.required) || incomplete ? { required: true } : {}),
    }
  }
  if (Array.isArray(value)) {
    const selected = value.filter((item) => typeof item === "string")
    return {
      ...describe(key, hint),
      type: "multiselect",
      options: hint?.options ?? Array.from(new Set(selected), (item) => ({ value: item, label: item })),
      custom: hint?.options === undefined,
      default: selected,
      readOnly: !editable,
      ...(editable && hint?.required ? { required: true } : {}),
    }
  }
  // A read-only empty text is shown as it is, whatever its kind would ask of an answer.
  const kind = !editable && value === "" ? "text" : kindOf(hint, value)
  const field = toScalarField({
    key,
    hint,
    kind,
    editable,
    required: kind === "select" ? hint?.required !== false : hint?.required || ACCEPTS[kind] !== "string",
  })
  // The kind takes this value's type: validate checked it.
  return { ...field, default: value } as Form.Field
}

function toScalarField(input: {
  readonly key: string
  readonly hint: Propose.FieldHint | undefined
  readonly kind: Propose.FieldKind
  readonly editable: boolean
  readonly required: boolean
}): Form.TableColumn {
  const base = {
    ...describe(input.key, input.hint),
    readOnly: !input.editable,
    ...(input.editable && input.required ? { required: true } : {}),
  }
  const kind = input.kind
  if (kind === "boolean") return { ...base, type: kind }
  if (kind === "number" || kind === "integer")
    return {
      ...base,
      type: kind,
      ...(input.hint?.min === undefined ? {} : { minimum: input.hint.min }),
      ...(input.hint?.max === undefined ? {} : { maximum: input.hint.max }),
    }
  return {
    ...base,
    type: "string",
    ...(kind === "url" || kind === "date" || kind === "date-time" ? { format: FORMATS[kind] } : {}),
    ...(kind === "select" ? { options: input.hint?.options, custom: false } : {}),
    ...(input.hint?.placeholder === undefined ? {} : { placeholder: input.hint.placeholder }),
  }
}

function invalidValue(input: Input, key: string) {
  const value = input.data[key]
  const columns = columnKeys(input, key)
  if (columns.length === 0) {
    if (isRows(value)) return `The rows of "${key}" have no columns`
    return invalidHint(key, hintFor(input, key), [value])
  }
  const hint = hintFor(input, key)
  if (hint?.kind || hint?.options || hint?.min !== undefined || hint?.max !== undefined)
    return `"${key}" is a list of rows, so set kind, options, min and max on its columns, as in "${key}.${columns[0]}"`
  const rows = isRows(value) ? value : []
  if (hint?.required && rows.length === 0) return `"${key}" is required but has no rows, and the user can't add any`
  for (const column of columns) {
    const path = `${key}.${column}`
    const hint = hintFor(input, path)
    if (hint?.kind === "multiselect") return `"${path}" is a column, which can't be a multiselect`
    const invalid = invalidHint(path, hint, cellsOf(rows, column))
    if (invalid) return invalid
  }
}

function invalidHint(path: string, hint: Propose.FieldHint | undefined, values: ReadonlyArray<Propose.Value>) {
  const kind = kindOf(hint, values[0])
  const mismatch = values.find((value) => typeOf(value) !== ACCEPTS[kind])
  if (mismatch !== undefined) return `"${path}" is ${kind}, which takes a ${ACCEPTS[kind]}, not a ${typeOf(mismatch)}`
  if (kind === "select" && !hint?.options?.length) return `"${path}" is a select, so it needs options`
  if (hint?.options && kind !== "select" && kind !== "multiselect")
    return `"${path}" is ${kind}, so it can't have options`
  if ((hint?.min !== undefined || hint?.max !== undefined) && ACCEPTS[kind] !== "number")
    return `"${path}" is ${kind}, so it can't have min or max`
}

function kindOf(hint: Propose.FieldHint | undefined, value: Propose.Value | undefined): Propose.FieldKind {
  if (hint?.kind) return hint.kind
  if (Array.isArray(value)) return "multiselect"
  if (typeof value === "number") return "number"
  if (typeof value === "boolean") return "boolean"
  return hint?.options ? "select" : "text"
}

function typeOf(value: Propose.Value) {
  return Array.isArray(value) ? "list of strings" : typeof value
}

function isRows(value: Propose.Value): value is ReadonlyArray<Propose.Row> {
  return Array.isArray(value) && value.length > 0 && typeof value[0] === "object"
}

function cellsOf(rows: ReadonlyArray<Propose.Row>, column: string) {
  return rows.flatMap((row) => (Object.hasOwn(row, column) ? [row[column]] : []))
}

function rowID(index: number) {
  return `r${index}`
}

/** Asks the form's own validation, so the two can't disagree on what a proposed row may hold. */
function refusesEmpty(column: Form.TableColumn) {
  if (column.type !== "string") return false
  const rows = [{ id: rowID(0), cells: { [column.key]: "" } }]
  return Form.validateFields([{ key: "table", type: "table", columns: [column], rows }]) !== undefined
}

/** Keys every object inherits read as present on an answer that leaves them out. */
function isForbidden(key: string) {
  return key === "prototype" || Object.hasOwn(Object.prototype, key)
}

/** A list's columns: the keys of its rows, then those only a hint names. Empty for any other value. */
function columnKeys(input: Input, key: string) {
  const value = input.data[key]
  if (!Array.isArray(value) || (value.length > 0 && !isRows(value))) return []
  const hinted = (input.fields ?? []).flatMap((hint) =>
    hint.key.startsWith(`${key}.`) ? [hint.key.slice(key.length + 1)] : [],
  )
  return Array.from(new Set([...(isRows(value) ? value.flatMap((row) => Object.keys(row)) : []), ...hinted]))
}

function hintFor(input: Input, path: string) {
  return input.fields?.find((hint) => hint.key === path)
}

function isEditable(input: Input, path: string) {
  return input.editable?.includes(path) ?? false
}

function describe(key: string, hint: Propose.FieldHint | undefined) {
  return {
    key,
    ...(hint?.label === undefined ? {} : { title: hint.label }),
    ...(hint?.help === undefined ? {} : { description: hint.help }),
  }
}

function preview(value: string) {
  const line = value.replace(/\s+/g, " ").trim()
  return line.length > MESSAGE_VALUE_CHARS ? `${line.slice(0, MESSAGE_VALUE_CHARS)}…` : line
}
