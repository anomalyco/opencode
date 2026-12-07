import { Schema } from "effect"
import { format } from "prettier"
import { SchemaURL, ThemeDocument } from "../src/tui/schema.js"

const target = process.argv[2]
if (!target) throw new Error("A schema output path is required")

// The token tree repeats across base, modes and states; sharing repeated parts keeps the file small.
const shared = { count: 0 }
const document = Schema.toJsonSchemaDocument(ThemeDocument, {
  onExcessProperty: "error",
  referencePolicy: (input) => input.identifier ?? (input.occurrences > 1 ? `Shared${++shared.count}` : undefined),
})
await Bun.write(
  target,
  await format(
    JSON.stringify({
      $schema: "https://json-schema.org/draft/2020-12/schema",
      $id: SchemaURL,
      ...document.schema,
      ...(Object.keys(document.definitions).length ? { $defs: document.definitions } : {}),
    }),
    { parser: "json", printWidth: 120 },
  ),
)