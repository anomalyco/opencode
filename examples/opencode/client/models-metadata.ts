// models-metadata plugin for OpenCode: recognize the grammar a /models response carries
// (describedby OCI descriptors) and validate keys leniently.
//
// It adds two things and changes nothing else:
//   - a `models_metadata` tool that validates a facts document or a listing item against the grammar,
//   - an `http.response` hook that checks every /models response a provider returns and logs a
//     warning per key outside the spec. The response is read through a clone: it is never altered,
//     never rejected, and a broken document never fails the request.
//
// Install: copy this file, grammar.v0.paths.tsv and oracle.ts into .opencode/plugins/models-metadata/
// (or into a plugin package's src/).
import { readFileSync } from "node:fs"
import { Plugin } from "@opencode/plugin"
import { Schema } from "effect"
import { Grammar } from "./oracle.ts"

const grammar = new Grammar(readFileSync(new URL("./grammar.v0.paths.tsv", import.meta.url), "utf8"))

function listingItems(document: unknown): unknown[] {
  const data = (document as { data?: unknown }).data
  return Array.isArray(data) ? data : [document]
}

function checkListing(document: unknown): { path: string; message: string }[] {
  return listingItems(document).flatMap((item) => grammar.checkListingItem(item))
}

export default Plugin.define({
  id: "models-metadata",
  setup: async (ctx) => {
    await ctx.tool.transform((tools) => {
      tools.add({
        name: "models_metadata",
        options: { codemode: false },
        description:
          "Validate a facts document or a /models listing item against the models-metadata grammar. Returns warnings for keys outside the spec; never throws on the document.",
        input: Schema.Struct({
          action: Schema.Literal("validate_facts", "validate_listing", "grammar"),
          document: Schema.optional(Schema.String),
          path: Schema.optional(Schema.String),
          section: Schema.optional(Schema.String),
        }),
        output: Schema.Struct({
          warnings: Schema.Array(Schema.Struct({ path: Schema.String, message: Schema.String })),
          warning_count: Schema.Number,
        }),
        execute: async (params) => {
          if (params.action === "grammar") {
            const paths = [...grammar.paths.keys()].filter((p) => p.startsWith(params.section ?? "")).sort()
            const text = JSON.stringify({ count: paths.length, paths }, null, 1)
            return { output: { warnings: [], warning_count: 0 }, content: text }
          }
          let document: unknown
          try {
            document = params.document?.trim()
              ? JSON.parse(params.document)
              : params.path?.trim()
                ? JSON.parse(readFileSync(params.path, "utf8"))
                : null
          } catch (error) {
            const warnings = [{ path: "(document)", message: `document is not readable JSON: ${(error as Error).message}` }]
            return { output: { warnings, warning_count: warnings.length }, content: JSON.stringify(warnings, null, 1) }
          }
          if (document === null) {
            const warnings = [{ path: "(document)", message: "pass document (JSON text) or path (a file)" }]
            return { output: { warnings, warning_count: warnings.length }, content: JSON.stringify(warnings, null, 1) }
          }
          const warnings =
            params.action === "validate_listing" ? checkListing(document) : grammar.check(document)
          return { output: { warnings, warning_count: warnings.length }, content: JSON.stringify(warnings, null, 1) }
        },
      })
    })

    await ctx.session.hook("http.response", async (event) => {
      const url = event.request.url
      if (!url.includes("/models")) return
      try {
        const body = await event.response.clone().text()
        const document: unknown = JSON.parse(body)
        const warnings = Array.isArray((document as { data?: unknown }).data)
          ? checkListing(document)
          : grammar.check(document)
        for (const warning of warnings) {
          console.warn(`[models-metadata] ${url} ${warning.path}: ${warning.message}`)
        }
      } catch (error) {
        // A body that is not JSON, or a grammar the walker cannot read, is itself a warning.
        console.warn(`[models-metadata] ${url} not checked: ${(error as Error).message}`)
      }
    })
  },
})
