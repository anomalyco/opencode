import type { FormField, FormValue } from "@opencode/client"

// The fields with one value. A table is answered through its cells and rows, see `formTableRows`.
export type FormAnswerField = Exclude<FormField, { type: "external" | "table" }>
export type FormTableField = Extract<FormField, { type: "table" }>
export type FormTableRow = FormTableField["rows"][number]
export type FormTableColumn = FormTableField["columns"][number]
export type FormAnswers = Readonly<Record<string, FormValue | undefined>>

export type FormTableChange =
  | { type: "removed"; key: string; row: FormTableRow }
  | {
      type: "edited"
      key: string
      row: FormTableRow
      column: FormTableColumn
      before: FormValue | undefined
      after: FormValue | undefined
    }

export type FormRow = {
  value: string | boolean
  label: string
  description?: string
}

export function isFormAnswerField(field: FormField): field is FormAnswerField {
  return field.type !== "external" && field.type !== "table"
}

export function formLabel(field: FormField) {
  return field.title ?? (field.type === "external" ? field.url : field.key)
}

export function formInitialValues(fields: ReadonlyArray<FormField>) {
  return {
    answers: Object.fromEntries(
      fields.flatMap((field) =>
        isFormAnswerField(field) && field.default !== undefined ? [[field.key, field.default]] : [],
      ),
    ) as Record<string, FormValue | undefined>,
    custom: Object.fromEntries(
      fields.flatMap((field): (readonly [string, FormValue])[] => {
        if (field.type === "table")
          return field.rows.flatMap((row) =>
            field.columns.flatMap((column) => {
              const value = row.cells[column.key]
              return value !== undefined && formCustomValue(column, value)
                ? [[formCellKey(field, row.id, column.key), value] as const]
                : []
            }),
          )
        if (field.type !== "string" || field.default === undefined) return []
        return formCustomValue(field, field.default) ? [[field.key, field.default]] : []
      }),
    ) as Record<string, string>,
  }
}

/** Whether the value is a text typed instead of one of the options. */
export function formCustomValue(field: FormField, value: FormValue | undefined) {
  if (field.type !== "string" || !field.options || !field.custom || typeof value !== "string") return false
  return !field.options.some((option) => option.value === value)
}

/** Whether the user can change anything in the field. */
export function formEditable(field: FormField) {
  if (field.type === "external") return false
  if (field.readOnly) return false
  return field.type !== "table" || field.removable === true || field.columns.some((column) => !column.readOnly)
}

/** Under which key a table cell's value is kept among the answers while the form is edited. */
export function formCellKey(field: FormTableField, rowID: string, columnKey: string) {
  return JSON.stringify([field.key, rowID, columnKey])
}

/** Under which key the answers hold `false` for a removed row. */
export function formRowKey(field: FormTableField, rowID: string) {
  return JSON.stringify([field.key, rowID])
}

/** The cells of every table as answers, so one editor serves fields and cells. */
export function formTableValues(fields: ReadonlyArray<FormField>): Record<string, FormValue | undefined> {
  return Object.fromEntries(
    fields.flatMap((field) =>
      field.type === "table"
        ? field.rows.flatMap((row) =>
            field.columns.map((column) => [formCellKey(field, row.id, column.key), row.cells[column.key]] as const),
          )
        : [],
    ),
  )
}

/** The rows of a table as answered: the kept ones in their proposed order, with the current cells. */
export function formTableRows(field: FormTableField, answers: FormAnswers): FormTableRow[] {
  return field.rows
    .filter((row) => answers[formRowKey(field, row.id)] !== false)
    .map((row) => ({
      id: row.id,
      cells: Object.fromEntries(
        field.columns.flatMap((column) => {
          const value = answers[formCellKey(field, row.id, column.key)]
          return value === undefined || Array.isArray(value) ? [] : [[column.key, value] as const]
        }),
      ),
    }))
}

/** What the given rows change of the proposed ones. A removed row counts once, whatever its cells were. */
export function formTableChanges(field: FormTableField, rows: ReadonlyArray<FormTableRow>): FormTableChange[] {
  return field.rows.flatMap((row): FormTableChange[] => {
    const current = rows.find((item) => item.id === row.id)
    if (!current) return [{ type: "removed", key: formRowKey(field, row.id), row }]
    return field.columns.flatMap((column) => {
      const before = row.cells[column.key]
      const after = current.cells[column.key]
      if (formSameValue(before, after)) return []
      return [{ type: "edited" as const, key: formCellKey(field, row.id, column.key), row, column, before, after }]
    })
  })
}

// Ignores differences the editors make on their own: selection order, line endings, and an empty text read as no answer.
export function formSameValue(before: FormValue | undefined, after: FormValue | undefined) {
  if (Array.isArray(before) && Array.isArray(after)) {
    const previous = formSelections(before)
    const next = formSelections(after)
    return (
      previous.length === next.length &&
      previous.every((item) => next.includes(item)) &&
      next.every((item) => previous.includes(item))
    )
  }
  if (before === "") return after === "" || after === undefined
  if (typeof before === "string" && typeof after === "string")
    return before.replace(/\r\n?/g, "\n") === after.replace(/\r\n?/g, "\n")
  return before === after
}

export function formTextual(field: FormField | undefined) {
  if (!field) return false
  return field.type === "number" || field.type === "integer" || (field.type === "string" && !field.options)
}

export function formCustom(field: FormField | undefined) {
  if (!field) return false
  if (field.type === "string" && field.options) return field.custom === true
  return field.type === "multiselect" && field.custom === true
}

export function formRows(field: FormField | undefined): FormRow[] {
  if (!field) return []
  if (field.type === "boolean")
    return [
      { value: true, label: "Yes" },
      { value: false, label: "No" },
    ]
  const options = field.type === "multiselect" ? field.options : field.type === "string" ? field.options : undefined
  if (!options) return []
  return options.map((option) => ({
    value: option.value,
    label: option.label,
    description: option.description,
  }))
}

export function formSelected(field: FormField | undefined, value: FormValue | undefined) {
  if (!field || value === undefined || Array.isArray(value)) return 0
  const rows = formRows(field)
  const index = rows.findIndex((row) => row.value === value)
  if (index !== -1) return index
  if (typeof value === "string" && formCustom(field)) return rows.length
  return 0
}

/** The first thing wrong with a table's rows, and the row to point at. */
export function formTableProblem(field: FormTableField, rows: ReadonlyArray<FormTableRow>) {
  if (!formEditable(field)) return
  if (field.required && rows.length === 0) return { message: "Keep at least one row" }
  if (!field.removable && rows.length < field.rows.length) return { message: "Rows cannot be removed" }
  for (const row of rows) {
    for (const column of field.columns) {
      const message = formValidateValue(column, row.cells[column.key])
      if (message) return { row, message: `${formLabel(column)}: ${message}` }
    }
  }
}

export function formValidateValue(field: FormAnswerField, value: FormValue | undefined): string | undefined {
  if (field.readOnly) return
  if (value === undefined) return field.required ? "Answer required" : undefined
  if (field.required && (value === "" || (Array.isArray(value) && value.length === 0)))
    return field.type === "multiselect" ? "Select at least one option" : "Answer required"
  if (field.type === "string") {
    if (typeof value !== "string") return "Expected text"
    if (field.minLength !== undefined && value.length < field.minLength)
      return `Must be at least ${field.minLength} characters`
    if (field.maxLength !== undefined && value.length > field.maxLength)
      return `Must be at most ${field.maxLength} characters`
    if (field.pattern !== undefined) {
      try {
        if (!new RegExp(field.pattern).test(value)) return `Must match pattern: ${field.pattern}`
      } catch {
        return `Invalid pattern: ${field.pattern}`
      }
    }
    if (field.format === "email" && !/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(value)) return "Expected an email address"
    if (field.format === "uri" && !validURL(value)) return "Expected a URL"
    if (field.format === "date" && !validDate(value)) return "Expected a date (YYYY-MM-DD)"
    if (field.format === "date-time" && Number.isNaN(new Date(value).getTime())) return "Expected a date and time"
    if (field.options && !field.custom && !field.options.some((option) => option.value === value))
      return "Select an available option"
    return
  }
  if (field.type === "number" || field.type === "integer") {
    if (typeof value !== "number" || !Number.isFinite(value)) return "Expected a number"
    if (field.type === "integer" && !Number.isInteger(value)) return "Expected an integer"
    if (typeof field.minimum === "number" && value < field.minimum) return `Must be at least ${field.minimum}`
    if (typeof field.maximum === "number" && value > field.maximum) return `Must be at most ${field.maximum}`
    return
  }
  if (field.type === "boolean") return typeof value === "boolean" ? undefined : "Expected yes or no"
  if (!Array.isArray(value)) return "Expected selections"
  if (field.minItems !== undefined && value.length < field.minItems) return `Select at least ${field.minItems}`
  if (field.maxItems !== undefined && value.length > field.maxItems) return `Select at most ${field.maxItems}`
  if (!field.custom && value.some((item) => !field.options.some((option) => option.value === item)))
    return "Select only available options"
}

export function formDisplayValue(field: FormAnswerField, value: FormValue | undefined, emptyMultiselect: string) {
  if (value === undefined) return ""
  const label = (item: string | number | boolean) =>
    formRows(field).find((row) => row.value === item)?.label ?? String(item)
  if (Array.isArray(value)) return value.length === 0 ? emptyMultiselect : formSelections(value).map(label).join(", ")
  return label(value)
}

export function formToggleMultiselect(value: FormValue | undefined, item: string) {
  const values = formSelections(value)
  const index = values.indexOf(item)
  return index === -1 ? [...values, item] : values.toSpliced(index, 1)
}

export function formSetMultiselectCustom(value: FormValue | undefined, previous: string | undefined, next: string) {
  const values = formSelections(value)
  const index = previous ? values.indexOf(previous) : -1
  const current = index === -1 ? [...values] : values.toSpliced(index, 1)
  return next && !current.includes(next) ? [...current, next] : current
}

export function formSelections(value: FormValue | undefined) {
  return Array.isArray(value) ? value.filter((item) => typeof item === "string") : []
}

function validURL(value: string) {
  try {
    new URL(value)
    return true
  } catch {
    return false
  }
}

function validDate(value: string) {
  if (!/^\d{4}-\d{2}-\d{2}$/.test(value)) return false
  const date = new Date(`${value}T00:00:00.000Z`)
  return !Number.isNaN(date.getTime()) && date.toISOString().slice(0, 10) === value
}
