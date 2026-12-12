import { Schema } from "effect"
import { format } from "prettier"
import { SchemaURL, ThemeDocument } from "../src/tui/schema.js"

interface JsonSchema {
  readonly [key: string]: unknown
}

// The TUI reads V1 (`defs` + `theme`) and V2 (`base` + `light`/`dark`) theme files from the same directories, and both
// name this URL, so the published schema accepts either. The V2 shape is generated from ThemeDocument; V1 is frozen in
// theme-v1.json, the last schema the V1 runtime published, and marked deprecated.
const target = process.argv[2]
if (!target) throw new Error("A schema output path is required")

const legacy: JsonSchema & { definitions: Record<string, JsonSchema> } = await Bun.file(
  new URL("./theme-v1.json", import.meta.url),
).json()
// The token tree repeats across base, modes and states; sharing repeated parts keeps the file small.
const shared = { count: 0 }
const current = Schema.toJsonSchemaDocument(ThemeDocument, {
  onExcessProperty: "error",
  referencePolicy: (input) => input.identifier ?? (input.occurrences > 1 ? `Shared${++shared.count}` : undefined),
})
const { $schema: _, definitions, ...previous } = legacy
// V1 definitions move into $defs under a V1 prefix so they can't collide with the generated V2 names.
const v1 = (value: JsonSchema) =>
  JSON.parse(JSON.stringify(value).replaceAll('"#/definitions/', '"#/$defs/V1')) as JsonSchema

await Bun.write(
  target,
  await format(
    JSON.stringify({
      $schema: "https://json-schema.org/draft/2020-12/schema",
      $id: SchemaURL,
      anyOf: [current.schema, { ...v1(previous), deprecated: true }],
      $defs: {
        ...current.definitions,
        ...Object.fromEntries(Object.entries(definitions).map(([name, schema]) => [`V1${name}`, v1(schema)])),
      },
    }),
    { parser: "json", printWidth: 120 },
  ),
)
