export * as WebFetchTool from "./webfetch.js"

import type { Context } from "@opencode/plugin/effect/plugin"
import { ToolFailure } from "@opencode/ai/effect"
import { Clock, Duration, Effect, Schema } from "effect"
import { FetchHttpClient, HttpClient, HttpClientError, HttpClientRequest, HttpClientResponse } from "effect/http"
import { Parser } from "htmlparser2"
import { Mime } from "../../mime.js"
import { Permission } from "../../permission.js"
import { convertHTMLToMarkdown, MAX_MARKDOWN_BYTES } from "../html-markdown.js"
import { collectBoundedResponseBody } from "../http-body.js"

export const name = "webfetch"
export const MAX_RESPONSE_BYTES = MAX_MARKDOWN_BYTES
export const DEFAULT_TIMEOUT_SECONDS = 30
export const MAX_TIMEOUT_SECONDS = 120

export const description = `Fetch content from an HTTP or HTTPS URL and return it as text, markdown, or HTML. Markdown is the default.

Use a more targeted tool when one is available. This tool is read-only. Large text results may be replaced with a preview while the complete output is retained in managed storage.`

const Timeout = Schema.Finite.check(Schema.isGreaterThan(0), Schema.isLessThanOrEqualTo(MAX_TIMEOUT_SECONDS))

export const Input = Schema.Struct({
  url: Schema.String.annotate({ description: "The HTTP or HTTPS URL to fetch content from" }),
  format: Schema.Literals(["text", "markdown", "html"])
    .annotate({ description: "The format to return the content in. Defaults to markdown." })
    .pipe(Schema.withDecodingDefaultKey(Effect.succeed("markdown" as const))),
  timeout: Schema.optionalKey(Timeout).annotate({
    description: `Optional timeout in seconds (maximum: ${MAX_TIMEOUT_SECONDS})`,
  }),
})

const Output = Schema.Struct({
  contentType: Schema.String,
  output: Schema.String,
})
type Format = (typeof Input.Type)["format"]

const acceptHeader = (format: Format) => {
  switch (format) {
    case "markdown":
      return "text/markdown;q=1.0, text/x-markdown;q=0.9, text/plain;q=0.8, text/html;q=0.7, */*;q=0.1"
    case "text":
      return "text/plain;q=1.0, text/markdown;q=0.9, text/html;q=0.8, */*;q=0.1"
    case "html":
      return "text/html;q=1.0, application/xhtml+xml;q=0.9, text/plain;q=0.8, text/markdown;q=0.7, */*;q=0.1"
  }
}

const headers = (format: Format, userAgent: string) => ({
  "User-Agent": userAgent,
  Accept: acceptHeader(format),
  "Accept-Language": "en-US,en;q=0.9",
})

const openCodeUserAgent =
  "Mozilla/5.0 AppleWebKit/537.36 (KHTML, like Gecko); compatible; OpenCode-User/1.0; +https://opencode.ai"

const isCloudflareChallenge = (error: unknown) => {
  if (!HttpClientError.isHttpClientError(error) || error.reason._tag !== "StatusCodeError") return false
  const response = error.reason.response
  return response.status === 403 && response.headers["cf-mitigated"] === "challenge"
}

const request = (url: string, format: Format, userAgent = openCodeUserAgent) =>
  HttpClientRequest.get(url).pipe(HttpClientRequest.setHeaders(headers(format, userAgent)))

const assertHttpUrl = (url: URL) => {
  if (url.protocol !== "http:" && url.protocol !== "https:") throw new Error("URL must use http:// or https://")
  // Rules match the URL, so `https://user@evil.com` would slip past a rule for `https://evil.com/*`.
  if (url.username || url.password) throw new Error("URL must not include credentials")
}

export const MAX_REDIRECTS = 10
const redirectStatuses = new Set([301, 302, 303, 307, 308])

type Timed = <A, E, R>(effect: Effect.Effect<A, E, R>) => Effect.Effect<A, E | Error, R>

const timeoutBudget = (seconds: number): Timed => {
  let remaining = Duration.toMillis(Duration.seconds(seconds))
  return (effect) =>
    Effect.gen(function* () {
      if (remaining <= 0) return yield* Effect.fail(new Error("Request timed out"))
      const started = yield* Clock.currentTimeMillis
      return yield* effect.pipe(
        Effect.timeoutOrElse({
          duration: Duration.millis(remaining),
          orElse: () => Effect.fail(new Error("Request timed out")),
        }),
        Effect.ensuring(
          Effect.gen(function* () {
            const elapsed = (yield* Clock.currentTimeMillis) - started
            remaining = Math.max(0, remaining - elapsed)
          }),
        ),
      )
    })
}

// Follows redirects here instead of in fetch so each new URL is checked against the permission rules first.
const execute = (
  http: HttpClient.HttpClient,
  check: (url: string) => Effect.Effect<void, Error>,
  timed: Timed,
  url: string,
  format: Format,
  userAgent = openCodeUserAgent,
  redirects = 0,
): Effect.Effect<HttpClientResponse.HttpClientResponse, Error> =>
  timed(
    http
      .execute(request(url, format, userAgent))
      .pipe(Effect.provideService(FetchHttpClient.RequestInit, { redirect: "manual" })),
  ).pipe(
    Effect.flatMap((response) => {
      const location = response.headers.location
      if (!redirectStatuses.has(response.status) || !location) return HttpClientResponse.filterStatusOk(response)
      if (redirects >= MAX_REDIRECTS) return Effect.fail(new Error(`Too many redirects (more than ${MAX_REDIRECTS})`))
      return Effect.gen(function* () {
        const next = yield* Effect.try({
          try: () => {
            const target = new URL(location, url)
            assertHttpUrl(target)
            target.hash = ""
            return target.href
          },
          catch: (error) => (error instanceof Error ? error : new Error(String(error))),
        })
        yield* check(next)
        return yield* execute(http, check, timed, next, format, userAgent, redirects + 1)
      })
    }),
  )

const collectBody = (response: HttpClientResponse.HttpClientResponse) =>
  collectBoundedResponseBody(
    response,
    MAX_RESPONSE_BYTES,
    () => new Error(`Response too large (exceeds ${MAX_RESPONSE_BYTES} byte limit)`),
  )

const mimeFrom = (contentType: string) => contentType.split(";", 1)[0]?.trim().toLowerCase() ?? ""
const isImageAttachment = (mime: string) =>
  mime.startsWith("image/") && mime !== "image/svg+xml" && mime !== "image/vnd.fastbidsheet"
const convert = (content: string, contentType: string, format: Format) => {
  if (!contentType.includes("text/html")) return content
  if (format === "markdown") return convertHTMLToMarkdown(content)
  if (format === "text") return extractTextFromHTML(content)
  return content
}

export const Plugin = {
  id: "opencode.tool.webfetch",
  effect: Effect.fn("WebFetchTool.Plugin")(function* (ctx: Context) {
    const http = yield* HttpClient.HttpClient
    const permission = yield* Permission.Service

    yield* ctx.tool
      .transform((editor) =>
        editor.add({
          name,
          options: { codemode: false },
          description,
          input: Input,
          output: Output,
          execute: (input, context) =>
            Effect.gen(function* () {
              // Rules match the URL as written. The fragment is never sent, and would keep a rule for the exact
              // URL from matching.
              const url = input.url.split("#")[0]
              yield* Effect.try({
                try: () => assertHttpUrl(new URL(url)),
                catch: (error) => error,
              })

              yield* permission.assert({
                action: name,
                resources: [url],
                save: Permission.site(url),
                metadata: input,
                ...Permission.invocation(context),
              })

              const timed = timeoutBudget(input.timeout ?? DEFAULT_TIMEOUT_SECONDS)
              const check = (next: string) =>
                permission.assert({
                  action: name,
                  resources: [next],
                  save: Permission.site(next),
                  metadata: { ...input, url: next },
                  ...Permission.invocation(context),
                })
              const response = yield* execute(http, check, timed, url, input.format).pipe(
                Effect.catchIf(isCloudflareChallenge, () => execute(http, check, timed, url, input.format, "opencode")),
              )
              const contentType = response.headers["content-type"] || ""
              const mime = mimeFrom(contentType)
              if (isImageAttachment(mime))
                return yield* Effect.fail(new Error(`Unsupported fetched image content type: ${mime}`))
              if (!Mime.isTextual(mime))
                return yield* Effect.fail(new Error(`Unsupported fetched file content type: ${mime}`))
              const body = yield* timed(collectBody(response))
              const content = new TextDecoder().decode(body)
              const output = yield* Effect.try({
                try: () => convert(content, contentType, input.format),
                catch: (error) => error,
              })
              return { output: { contentType, output }, content: output, metadata: { contentType } }
            }).pipe(Effect.mapError((error) => new ToolFailure({ message: `Unable to fetch ${input.url}`, error }))),
        }),
      )
      .pipe(Effect.orDie)
  }),
}

export function extractTextFromHTML(html: string) {
  let text = ""
  let skipDepth = 0
  const parser = new Parser({
    onopentag(name) {
      if (skipDepth > 0 || ["script", "style", "noscript", "iframe", "object", "embed"].includes(name)) skipDepth++
    },
    ontext(input) {
      if (skipDepth === 0) text += input
    },
    onclosetag() {
      if (skipDepth > 0) skipDepth--
    },
  })
  parser.write(html)
  parser.end()
  return text.trim()
}

export { convertHTMLToMarkdown }
