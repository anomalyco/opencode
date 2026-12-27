export * as WebSearchTool from "./websearch.js"

import type { Context } from "@opencode/plugin/effect/plugin"
import { ToolFailure } from "@opencode/ai/effect"
import { Effect, Schema, Semaphore } from "effect"
import { HttpClientError } from "effect/http"
import { Flag } from "../../flag.js"
import { Form } from "../../form.js"
import { ToolFailureWithNote } from "../../session/to-session-error.js"
import { PermissionEdit } from "../../permission/edit.js"
import { Permission } from "../../permission.js"
import { WebSearch } from "../../websearch.js"
import { WebSearchMcp } from "../../plugin/websearch/mcp.js"

export const name = "websearch"
export const NO_RESULTS = "No search results found. Please try a different query."
const providerSelectionLock = Semaphore.makeUnsafe(1)
const httpErrors = new Map([
  [429, "Web search rate limited (HTTP 429)"],
  [401, "Web search authentication failed (HTTP 401)"],
])
const hostedPaymentRequired =
  "OpenCode Web Search requires payment (HTTP 402). Check workspace credits in Console → Settings → Billing or choose another websearch.provider."

export const description = `Search the web using the user's selected search integration. Use this for current information beyond knowledge cutoff.

The current year is ${new Date().getFullYear()}. Use this year when searching for recent information or current events.`

export const Input = Schema.Struct({
  query: Schema.String.annotate({ description: "Websearch query" }),
})

const Output = Schema.Array(
  Schema.Struct({
    url: WebSearch.Result.fields.url,
    title: WebSearch.Result.fields.title,
    published: WebSearch.Result.fields.time.fields.published,
    content: WebSearch.Result.fields.content,
  }),
)
export const Plugin = {
  id: "opencode.tool.websearch",
  effect: Effect.fn("WebSearchTool.Plugin")(function* (ctx: Context) {
    const permission = yield* Permission.Service
    const forms = yield* Form.Service
    const websearch = yield* WebSearch.Service
    const flags = yield* Flag.Service

    yield* ctx.tool
      .transform((editor) =>
        editor.add({
          name,
          // Pinned so quick questions call it without searching the catalog first.
          options: flags.current().full_codemode.enabled
            ? { codemode: { pinned: true, idempotent: true } }
            : { codemode: false },
          description,
          input: Input,
          output: Output,
          execute: (input, context) => {
            const effective = { query: input.query }
            return Effect.gen(function* () {
              const editable = context.codemode !== true && context.automation === undefined
              const fields = editable
                ? [{ key: "query", type: "string" as const, title: "Query", required: true, default: input.query }]
                : []
              const answer = yield* permission.assertEditable({
                action: name,
                resources: [input.query],
                save: ["*"],
                metadata: input,
                fields,
                ...Permission.invocation(context),
              })
              const approved =
                answer === undefined
                  ? input
                  : yield* Schema.decodeUnknownEffect(Input)(PermissionEdit.apply(input, fields, answer)).pipe(
                      Effect.mapError(
                        (error) => new ToolFailure({ message: "Edited arguments are invalid: " + error.message }),
                      ),
                    )
              effective.query = approved.query
              if (answer !== undefined)
                yield* permission.assertNotDenied({
                  action: name,
                  resources: [approved.query],
                  metadata: approved,
                  ...Permission.invocation(context),
                })
              const diff = answer === undefined ? undefined : PermissionEdit.changed(fields, answer)
              const search = (providerID?: WebSearch.ID) =>
                websearch.query(
                  { ...approved, providerID },
                  {
                    sessionID: context.sessionID,
                    onProvider: (provider) => context.progress({ provider: provider.id }),
                  },
                )
              const result = yield* search().pipe(
                Effect.catchTag("WebSearch.ProviderRequired", () => {
                  return providerSelectionLock
                    .withPermit(
                      Effect.gen(function* () {
                        if (yield* websearch.default()) return
                        const providers = (yield* ctx.websearch.providers()).data
                        const defaultProvider = providers[0]
                        if (!defaultProvider) return yield* new WebSearch.ProviderRequiredError()
                        const response = yield* forms.ask({
                          sessionID: context.sessionID,
                          title: "Web Search",
                          metadata: { kind: "websearch.provider" },
                          fields: [
                            {
                              key: "choice",
                              description: "Allow OpenCode to search the web for up-to-date information?",
                              type: "string",
                              required: true,
                              custom: false,
                              options: [
                                {
                                  value: "allow",
                                  label: `Allow search via ${providers.map((provider) => provider.name).join(", ")}`,
                                },
                                {
                                  value: "choose",
                                  label: "Choose another provider",
                                },
                                { value: "disable", label: "Disable web search" },
                              ],
                            },
                          ],
                        })
                        if (response.status === "cancelled")
                          return yield* Effect.fail(new Error("Web search cancelled"))
                        if (response.answer.choice === "disable") {
                          yield* websearch.select(false)
                          return yield* new WebSearch.DisabledError()
                        }
                        const selection =
                          response.answer.choice === "choose"
                            ? yield* forms.ask({
                                sessionID: context.sessionID,
                                title: "Choose a web search provider",
                                metadata: { kind: "websearch.provider" },
                                fields: [
                                  {
                                    key: "provider",
                                    description: "Choose a provider for web search.",
                                    type: "string",
                                    required: true,
                                    custom: false,
                                    options: providers.map((provider) => ({
                                      value: provider.id,
                                      label: provider.name,
                                    })),
                                  },
                                ],
                              })
                            : undefined
                        if (selection?.status === "cancelled")
                          return yield* Effect.fail(new Error("Web search cancelled"))
                        const providerID = selection?.answer.provider ?? "random"
                        if (providerID === "random") {
                          yield* websearch.select("random")
                          return
                        }
                        const provider = providers.find((provider) => provider.id === providerID)
                        if (!provider) return yield* new WebSearch.ProviderRequiredError()
                        yield* websearch.select(provider.id)
                        return provider.id
                      }),
                    )
                    .pipe(
                      Effect.timeoutOrElse({
                        duration: "1 minute",
                        orElse: () => Effect.fail(new Error("Web search cancelled")),
                      }),
                      Effect.flatMap(search),
                    )
                }),
                Effect.mapError((error) => {
                  if (Schema.is(WebSearch.ProviderRequiredError)(error))
                    return new ToolFailure({
                      message:
                        "No web search provider is configured. Connect a provider or set a search API key (https://opencode.ai/docs/websearch).",
                      error,
                    })
                  if (Schema.is(WebSearch.DisabledError)(error))
                    return new ToolFailure({
                      message: "Web search is disabled. Set websearch.provider or choose a provider to enable it.",
                      error,
                    })
                  const fallback = `Unable to search the web for ${approved.query}`
                  if (!Schema.is(WebSearch.RequestError)(error)) return new ToolFailure({ message: fallback, error })
                  const status = HttpClientError.isHttpClientError(error.cause)
                    ? error.cause.response?.status
                    : undefined
                  return new ToolFailure({
                    message: Schema.is(WebSearchMcp.ToolError)(error.cause)
                      ? `Web search failed: ${error.cause.message}`
                      : status === undefined
                        ? fallback
                        : status === 402 && error.providerID === "opencode"
                          ? hostedPaymentRequired
                          : (httpErrors.get(status) ?? `Web search request failed (HTTP ${status})`),
                    error,
                    metadata: { provider: error.providerID },
                  })
                }),
                Effect.mapError((error) =>
                  diff
                    ? new ToolFailureWithNote(
                        new ToolFailure({
                          message: error.message,
                          error: error.error,
                          metadata: { ...error.metadata, edited: { input: diff } },
                        }),
                        PermissionEdit.notice(diff),
                      )
                    : error,
                ),
              )
              const output = result.results.map((hit) => ({
                url: hit.url,
                ...(hit.title === undefined ? {} : { title: hit.title }),
                ...(hit.content === undefined ? {} : { content: hit.content }),
                ...(hit.time.published === undefined ? {} : { published: hit.time.published }),
              }))
              const content = result.results.length
                ? result.results
                    .map((result) => {
                      const title = result.title ?? result.url
                      const published = result.time.published
                        ? `\nPublished: ${new Date(result.time.published).toISOString()}`
                        : ""
                      return `## [${title}](${result.url})${published}${result.content ? `\n\n${result.content}` : ""}`
                    })
                    .join("\n\n")
                : NO_RESULTS
              const response = { output, content, metadata: { provider: result.providerID } }
              return diff ? PermissionEdit.annotate(response, diff) : response
            }).pipe(
              Effect.mapError((error) => {
                if (error instanceof ToolFailure) return error
                if (error instanceof Permission.BlockedError) return new ToolFailure({ message: error.message, error })
                if (error instanceof Permission.CorrectedError)
                  return new ToolFailure({ message: error.feedback, error })
                return new ToolFailure({ message: "Unable to search the web for " + effective.query, error })
              }),
            )
          },
        }),
      )
      .pipe(Effect.orDie)
  }),
}
