import { describe, expect } from "bun:test"
import { ConfigProvider, Effect } from "effect"
import { Headers } from "effect/http"
import { ai } from "../src/effect.js"
import { Auth } from "../src/route/auth.js"
import * as OpenAIChat from "../src/protocols/openai-chat.js"
import { Secret } from "../src/secret.js"
import { it } from "./lib/effect.js"
import { languageModel } from "./lib/model.js"

const request = ai.request({
  model: languageModel({ id: "fake-model", provider: "fake", api: OpenAIChat.api }),
  prompt: "hello",
})

const input = {
  request,
  method: "POST" as const,
  url: "https://example.test/v1/chat",
  body: "{}",
  headers: Headers.fromInput({ "x-existing": "yes" }),
}

const withEnv = (env: Record<string, string>) => Effect.provide(ConfigProvider.layer(ConfigProvider.fromEnv({ env })))

describe("Auth", () => {
  it.effect("a secret prints as <redacted> and only Secret.value reads it", () =>
    Effect.sync(() => {
      const secret = Secret.make("sk-fixture")
      expect([String(secret), JSON.stringify({ secret }), Bun.inspect(secret)]).toEqual([
        "<redacted>",
        '{"secret":"<redacted>"}',
        "<redacted>",
      ])
      expect(Secret.value(secret)).toBe("sk-fixture")
    }),
  )

  it.effect("renders a config credential as bearer auth", () =>
    Effect.gen(function* () {
      const headers = yield* Auth.config("OPENAI_API_KEY")
        .bearer()
        .apply(input)
        .pipe(withEnv({ OPENAI_API_KEY: "sk-test" }))

      expect(headers.authorization).toBe("Bearer sk-test")
      expect(headers["x-existing"]).toBe("yes")
    }),
  )

  it.effect("falls back between credential sources before rendering", () =>
    Effect.gen(function* () {
      const headers = yield* Auth.config("PRIMARY_KEY")
        .orElse(Auth.optional("fallback-key"))
        .pipe(Auth.header("x-api-key"))
        .apply(input)
        .pipe(withEnv({}))

      expect(headers["x-api-key"]).toBe("fallback-key")
      expect(headers["x-existing"]).toBe("yes")
    }),
  )

  it.effect("composes header auth in sequence", () =>
    Effect.gen(function* () {
      const headers = yield* Auth.header("x-tenant-id", "tenant-1").andThen(Auth.bearer("gateway-token")).apply(input)

      expect(headers["x-tenant-id"]).toBe("tenant-1")
      expect(headers.authorization).toBe("Bearer gateway-token")
      expect(headers["x-existing"]).toBe("yes")
    }),
  )

  it.effect("renders a direct secret as a custom header", () =>
    Effect.gen(function* () {
      const headers = yield* Auth.header("api-key", "direct-key").apply(input)

      expect(headers["api-key"]).toBe("direct-key")
      expect(headers["x-existing"]).toBe("yes")
    }),
  )

  it.effect("falls back between full auth values", () =>
    Effect.gen(function* () {
      const headers = yield* Auth.config("OPENAI_API_KEY")
        .bearer()
        .orElse(Auth.bearer("supplied"))
        .apply(input)
        .pipe(withEnv({}))

      expect(headers.authorization).toBe("Bearer supplied")
      expect(headers["x-existing"]).toBe("yes")
    }),
  )

  it.effect("reports a missing config credential as Authentication naming the variable", () =>
    Effect.gen(function* () {
      const error = yield* Auth.toEffect(Auth.config("OPENAI_API_KEY").bearer())(input).pipe(withEnv({}), Effect.flip)

      expect(error.reason._tag).toBe("Authentication")
      expect(error.message).toContain("OPENAI_API_KEY is not set")
    }),
  )

  it.effect("can intentionally leave auth untouched", () =>
    Effect.gen(function* () {
      const headers = yield* Auth.none.apply(input)

      expect(headers.authorization).toBeUndefined()
      expect(headers["x-existing"]).toBe("yes")
    }),
  )

  it.effect("defaults Authorization header prefix to Bearer regardless of casing", () =>
    Effect.gen(function* () {
      const apiKey = Auth.apiKey("MY_KEY", { header: "Authorization" })
      expect(apiKey.prefix).toBe("Bearer ")
      expect(Auth.apiKey("MY_KEY", { header: "Authorization", prefix: "" }).prefix).toBe("")

      const headers = yield* Auth.fromAuthentication(apiKey, "sk-test").apply(input)
      expect(headers.authorization).toBe("Bearer sk-test")
    }),
  )
})
