export * as Propose from "./propose.js"

import { Schema } from "effect"
import { Form } from "./form.js"
import { optional } from "./schema.js"

export const Scalar = Schema.Union([Schema.String, Schema.Finite, Schema.Boolean])
export type Scalar = typeof Scalar.Type

export const Row = Schema.Record(Schema.String, Scalar)
export type Row = typeof Row.Type

export const Value = Schema.Union([
  Schema.String,
  Schema.Finite,
  Schema.Boolean,
  Schema.Array(Schema.String),
  Schema.Array(Row),
])
export type Value = typeof Value.Type

export const FieldKind = Schema.Literals([
  "text",
  "markdown",
  "number",
  "integer",
  "boolean",
  "select",
  "multiselect",
  "url",
  "date",
  "date-time",
])
export type FieldKind = typeof FieldKind.Type

export const FieldHint = Schema.Struct({
  key: Schema.String.annotate({ description: 'A data key, or "list.column" for one column of a list of rows' }),
  label: Schema.String.pipe(optional),
  kind: FieldKind.annotate({ description: "Inferred from the value when left out" }).pipe(optional),
  help: Schema.String.annotate({ description: "Short guidance shown with the field" }).pipe(optional),
  options: Schema.Array(Form.Option).annotate({ description: "Choices of a select or multiselect" }).pipe(optional),
  min: Schema.Finite.annotate({ description: "Smallest number allowed" }).pipe(optional),
  max: Schema.Finite.annotate({ description: "Largest number allowed" }).pipe(optional),
  required: Schema.Boolean.annotate({
    description: "The user may not leave it empty. Numbers and booleans always need a value",
  }).pipe(optional),
  placeholder: Schema.String.pipe(optional),
}).annotate({ identifier: "Propose.FieldHint" })
export interface FieldHint extends Schema.Schema.Type<typeof FieldHint> {}

export const AllowRule = Schema.Struct({
  action: Schema.String,
  resources: Schema.Array(Schema.String)
    .annotate({ description: 'Resource patterns, ["*"] by default' })
    .pipe(optional),
}).annotate({ identifier: "Propose.AllowRule" })
export interface AllowRule extends Schema.Schema.Type<typeof AllowRule> {}

export const Input = Schema.Struct({
  title: Schema.String.annotate({ description: "What the user approves, in a few words" }),
  data: Schema.Record(Schema.String, Value).annotate({
    description: "Everything the user should see, in order: scalars, lists of strings, and lists of flat rows",
  }),
  fields: Schema.Array(FieldHint).annotate({ description: "How to show and check values" }).pipe(optional),
  editable: Schema.Array(Schema.String)
    .annotate({
      description:
        'What the user may change; the rest is read-only. A data key makes that value editable, a list of rows by its key makes its rows removable, and "list.column" makes that column\'s cells editable',
    })
    .pipe(optional),
  allow: Schema.Array(AllowRule)
    .annotate({ description: "Permission rules the approved work needs, shown to the user" })
    .pipe(optional),
})
export interface Input extends Schema.Schema.Type<typeof Input> {}

export const Output = Schema.Struct({
  data: Schema.Record(Schema.String, Value).annotate({ description: "The approved values" }),
  edited: Schema.Record(Schema.String, Value)
    .annotate({ description: "Only the approved values that differ from the proposed ones" })
    .pipe(optional),
})
export interface Output extends Schema.Schema.Type<typeof Output> {}
