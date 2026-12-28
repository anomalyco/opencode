export * as PermissionEdit from "./edit.js"

import { Form } from "../form.js"
import type { Tool } from "@opencode/schema/tool"
import { isRecord } from "@opencode/util/record"
import { TextBoundary } from "@opencode/util/text-boundary"
import { Equal, type JsonSchema, Result, Schema } from "effect"
import { normalizeContent } from "../tool/runtime.js"

const FORBIDDEN_KEYS = new Set(["__proto__", "constructor", "prototype"])
const UNSUPPORTED_KEYWORDS = [
  "$ref",
  "oneOf",
  "allOf",
  "const",
  "not",
  "exclusiveMinimum",
  "exclusiveMaximum",
  "multipleOf",
]
const MAX_FIELDS = 12
const PREVIEW_CHARS = 200

/**
 * The form fields that let a user edit `input`, in schema order. An argument no field can edit is shown as a read-only
 * preview. Past the field limit, editable arguments win over previews. Empty when nothing is editable.
 */
export function fields(schema: JsonSchema.JsonSchema, input: unknown): ReadonlyArray<Form.Field> {
  return Result.try(() => {
    if (schema.type !== "object" || !isRecord(schema.properties) || !isRecord(input)) return []
    const prototype = Object.getPrototypeOf(input)
    if (prototype !== Object.prototype && prototype !== null) return []
    const required = new Set(Array.isArray(schema.required) ? schema.required : [])
    const properties = schema.properties
    const mapped = Array.from(new Set([...Object.keys(properties), ...Object.keys(input)])).flatMap((key) => {
      if (FORBIDDEN_KEYS.has(key)) return []
      const present = Object.hasOwn(input, key)
      if (!present && !required.has(key)) return []
      const property = Object.hasOwn(properties, key) ? properties[key] : undefined
      const value = present ? input[key] : undefined
      const field = mapField(key, property, value, required.has(key)) ?? preview(key, property, value)
      return field ? [field] : []
    })
    const editable = mapped.filter((field) => !isReadOnly(field)).slice(0, MAX_FIELDS)
    if (editable.length === 0) return []
    const kept = new Set([...editable, ...mapped.filter(isReadOnly).slice(0, MAX_FIELDS - editable.length)])
    return mapped.filter((field) => kept.has(field))
  }).pipe(Result.getOrElse(() => []))
}

function isReadOnly(field: Form.Field) {
  return field.type !== "external" && field.readOnly === true
}

// JSON escapes line breaks, so the preview is always a single line.
function preview(key: string, property: unknown, value: unknown): Form.Field | undefined {
  if (value === undefined) return
  const text = JSON.stringify(value)
  const schema = isRecord(property) ? property : {}
  return {
    key,
    type: "string",
    title: typeof schema.title === "string" ? schema.title : key,
    ...(typeof schema.description === "string" ? { description: schema.description } : {}),
    readOnly: true,
    default: text.length > PREVIEW_CHARS ? TextBoundary.head(text, PREVIEW_CHARS) + "…" : text,
  }
}

function supported(value: unknown): value is Record<string, unknown> {
  return isRecord(value) && !UNSUPPORTED_KEYWORDS.some((key) => key in value)
}

function unwrap(property: unknown, value: unknown): Record<string, unknown> | undefined {
  if (!supported(property)) return
  if ("anyOf" in property) {
    const variants = property.anyOf
    if (value == null || !Array.isArray(variants) || variants.length !== 2) return
    const index = variants.findIndex((item) => supported(item) && item.type === "null")
    if (index < 0) return
    const inner: unknown = variants[1 - index]
    if (!supported(inner) || "anyOf" in inner || typeof inner.type !== "string") return
    return { ...inner, ...property, type: inner.type }
  }
  const types = property.type
  if (!Array.isArray(types)) return property
  if (value == null || types.length !== 2 || !types.includes("null")) return
  return { ...property, type: types.find((type) => type !== "null") }
}

function options(items: Record<string, unknown>) {
  if (Array.isArray(items.enum) && items.enum.length && items.enum.every((value) => typeof value === "string")) {
    return items.enum.map((value) => ({ value, label: value }))
  }
  if (!Array.isArray(items.anyOf) || !items.anyOf.length) return
  const result: { value: string; label: string }[] = []
  for (const item of items.anyOf) {
    if (!isRecord(item) || typeof item.const !== "string" || typeof item.title !== "string") return
    result.push({ value: item.const, label: item.title })
  }
  return result
}

const isField = Schema.is(Form.Field)

function validField(candidate: unknown, key: string, value: unknown) {
  if (!isField(candidate)) return
  if (value !== undefined && Form.validateAnswer([candidate], { [key]: value as Form.Answer[string] }) !== undefined)
    return
  return candidate
}

function mapField(key: string, property: unknown, value: unknown, required: boolean) {
  const schema = unwrap(property, value)
  if (!schema) return
  const base = { key, title: schema.title ?? key, description: schema.description, required, default: value }
  const type = schema.type
  if (type === "string") {
    const choices = schema.enum === undefined ? undefined : options({ enum: schema.enum })
    if (schema.enum !== undefined && !choices) return
    return validField(
      {
        ...base,
        type,
        format: ["email", "uri", "date", "date-time"].includes(String(schema.format)) ? schema.format : undefined,
        minLength: schema.minLength,
        maxLength: schema.maxLength,
        pattern: schema.pattern,
        ...(choices && { options: choices, custom: false }),
      },
      key,
      value,
    )
  }
  if (type === "integer" || type === "number") {
    if ("enum" in schema) return
    if (value !== undefined && (!Number.isFinite(value) || (type === "integer" && !Number.isInteger(value)))) return
    return validField({ ...base, type, minimum: schema.minimum, maximum: schema.maximum }, key, value)
  }
  if (type === "boolean") {
    if ("enum" in schema) return
    return validField({ ...base, type }, key, value)
  }
  if (type !== "array" || !supported(schema.items)) return
  if (schema.items.type !== undefined && schema.items.type !== "string") return
  return validField(
    {
      ...base,
      type: "multiselect",
      options: options(schema.items),
      custom: false,
      minItems: schema.minItems,
      maxItems: schema.maxItems,
    },
    key,
    value,
  )
}

function answered(field: Form.Field, answer: Form.Answer) {
  if (!Object.hasOwn(answer, field.key)) return
  const value = answer[field.key]
  if (value === "" && field.type !== "external" && field.type !== "table" && !field.required && field.default !== "")
    return
  return value
}

export function apply(
  input: Readonly<Record<string, unknown>>,
  fields: ReadonlyArray<Form.Field>,
  answer: Form.Answer,
) {
  const result = { ...input }
  for (const field of fields) {
    if (isReadOnly(field)) continue
    const value = answered(field, answer)
    if (value !== undefined) result[field.key] = value
    if (value === undefined && field.type !== "external" && !field.required) delete result[field.key]
  }
  return result
}

export function changed(
  fields: ReadonlyArray<Form.Field>,
  answer: Form.Answer,
): Record<string, Form.Answer[string] | null> {
  return Object.fromEntries(
    fields.flatMap((field) => {
      if (field.type === "external" || isReadOnly(field)) return []
      const value = answered(field, answer)
      if (Equal.equals(field.type === "table" ? field.rows : field.default, value)) return []
      return [[field.key, value ?? null] as const]
    }),
  )
}

export function notice(changed: Record<string, unknown>) {
  return (
    "The user edited this tool call before approving it. It ran with these arguments instead of yours: " +
    JSON.stringify(changed)
  )
}

/** What an edited call's result or failure reports. Code Mode shows the model `note`, since a script may drop the content. */
export function metadata(changed: Record<string, unknown>) {
  return { edited: { input: changed }, note: notice(changed) }
}

export function annotate(result: Tool.Result, changed: Record<string, unknown>): Tool.Result {
  return {
    ...result,
    content: [{ type: "text", text: notice(changed) }, ...normalizeContent(result.content, result.output)],
    metadata: { ...result.metadata, ...metadata(changed) },
  }
}
