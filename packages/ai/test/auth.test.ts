import { describe, expect } from "bun:test"
import { ConfigProvider, Effect } from "effect"
import { Headers, HttpClientRequest } from "effect/http"
import { ai } from "../src/effect.js"
import { Media } from "../src/media.js"
import { AmazonBedrock } from "../src/providers/amazon-bedrock.js"
import { Anthropic } from "../src/providers/anthropic.js"
import { Azure } from "../src/providers/azure.js"
import { OpenAI } from "../src/providers/openai.js"
import { Auth } from "../src/route/auth.js"
import type { RequestExecutor } from "../src/route/executor.js"
import * as OpenAIChat from "../src/protocols/openai-chat.js"
import { Secret } from "../src/secret.js"
import { it } from "./lib/effect.js"
import { dynamicResponse } from "./lib/http.js"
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

  it.effect("rejects invalid credential header values without echoing the secret or raw cause", () =>
    Effect.gen(function* () {
      const cases = [
        ["authorization", Auth.bearer("sk-test\nsecret")],
        ["x-api-key", Auth.header("x-api-key", "sk-test\rsecret")],
        ["api-key", Auth.header("api-key", "sk-test\0secret")],
        ["x-goog-api-key", Auth.header("x-goog-api-key", "sk-test\u0100secret")],
        [
          "authorization",
          Auth.custom((req) => Effect.succeed(Headers.set(req.headers, "authorization", "Bearer sk-test\nsecret"))),
        ],
      ] as const

      for (const [name, definition] of cases) {
        const error = yield* Auth.toEffect(definition)(input).pipe(Effect.flip)
        expect(error.reason._tag).toBe("Authentication")
        expect(error.message).toBe(`Invalid header value for "${name}"`)
        expect(error.reason.cause).toBeUndefined()
        expect(error.message).not.toContain("sk-test")
        expect(String(error.cause)).not.toContain("sk-test")
        expect(String(error.cause)).not.toContain("secret")
      }

      const callerError = yield* Auth.toEffect(Auth.none)({
        ...input,
        headers: Headers.fromInput({ Authorization: "Bearer sk-test\nsecret" }),
      }).pipe(Effect.flip)
      expect(callerError.reason._tag).toBe("Authentication")
      expect(callerError.message).toBe('Invalid header value for "authorization"')
      expect(callerError.reason.cause).toBeUndefined()
      expect(String(callerError.cause)).not.toContain("sk-test")

      const gatewayError = yield* Auth.toEffect(Auth.none)({
        ...input,
        headers: Headers.fromInput({ "cf-aig-authorization": "Bearer sk-test\nsecret" }),
      }).pipe(Effect.flip)
      expect(gatewayError.reason._tag).toBe("InvalidRequest")
      expect(gatewayError.message).toBe('Invalid header value for "cf-aig-authorization"')
      expect(gatewayError.reason.cause).toBeUndefined()
      expect(String(gatewayError.cause)).not.toContain("sk-test")

      const bedrockModel = AmazonBedrock.amazonBedrock({
        region: "us-east-1",
        auth: "sigv4",
        credentials: {
          region: "us-east-1",
          accessKeyId: "AKIAIOSFODNN7EXAMPLE",
          secretAccessKey: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
          sessionToken: "sk-test\nsecret",
        },
      }).model("anthropic.claude-sonnet-4-6")
      const bedrockError = yield* ai
        .generate({ model: bedrockModel, prompt: "hi" })
        .pipe(Effect.provide(dynamicResponse((incoming) => Effect.succeed(incoming.respond("")))), Effect.flip)
      expect(bedrockError.reason._tag).toBe("Authentication")
      expect(bedrockError.message).toBe('Invalid header value for "x-amz-security-token"')
      expect(bedrockError.reason.cause).toBeUndefined()
      expect(String(bedrockError.cause)).not.toContain("sk-test")

      // Fetch trims leading/trailing HTTP whitespace before validating, so do not be stricter than fetch.
      const trailing = yield* Auth.toEffect(Auth.bearer("sk-test\n"))(input)
      expect(trailing.authorization).toBe("Bearer sk-test\n")
      const padded = yield* Auth.toEffect(Auth.header("x-api-key", " sk-test\t"))(input)
      expect(padded["x-api-key"]).toBe(" sk-test\t")
    }),
  )
})

describe("caller http.headers precedence", () => {
  const capture = <A, E>(effect: Effect.Effect<A, E, RequestExecutor.Http>) =>
    Effect.gen(function* () {
      const seen: Array<Request> = []
      yield* effect.pipe(
        Effect.provide(
          dynamicResponse((incoming) =>
            Effect.gen(function* () {
              seen.push(yield* HttpClientRequest.toWeb(incoming.request).pipe(Effect.orDie))
              return incoming.respond("", { headers: { "content-type": "text/event-stream" } })
            }),
          ),
        ),
        Effect.flip,
      )
      return seen[0]!
    })

  it.effect("lets caller Authorization and Content-Type win over bearer auth and JSON default", () =>
    Effect.gen(function* () {
      const model = OpenAI.openai({ apiKey: "sk-provider" }).model("gpt-5")
      const req = yield* capture(
        ai.generate({
          model,
          prompt: "hi",
          http: {
            headers: {
              Authorization: "Bearer caller-token",
              "Content-Type": "application/json; charset=utf-8",
            },
          },
        }),
      )
      expect(req.headers.get("authorization")).toBe("Bearer caller-token")
      expect(req.headers.get("content-type")).toBe("application/json; charset=utf-8")
    }),
  )

  it.effect("still fails with Authentication when no credential is set and apiKey is not false", () =>
    Effect.gen(function* () {
      const error = yield* Auth.toEffect(Auth.config("OPENAI_API_KEY").bearer())({
        ...input,
        request: { http: { headers: { Authorization: "Bearer caller-token" } } },
        headers: Headers.fromInput({ Authorization: "Bearer caller-token" }),
      }).pipe(withEnv({}), Effect.flip)
      expect(error.reason._tag).toBe("Authentication")
    }),
  )

  it.effect("lets caller X-Api-Key win on Anthropic while still merging anthropic-beta", () =>
    Effect.gen(function* () {
      const model = Anthropic.anthropic({ apiKey: "sk-ant-provider" }).model("claude-sonnet-4-6")
      const req = yield* capture(
        ai.generate({
          model,
          prompt: "hi",
          http: {
            headers: {
              "X-Api-Key": "sk-ant-caller",
              "Anthropic-Beta": "custom-beta-1",
            },
          },
        }),
      )
      expect(req.headers.get("x-api-key")).toBe("sk-ant-caller")
      const betas = (req.headers.get("anthropic-beta") ?? "").split(",")
      expect(betas).toContain("custom-beta-1")
      expect(betas).toContain("interleaved-thinking-2025-05-14")
    }),
  )

  it.effect("lets caller headers win on media JSON requests and keeps multipart boundary", () =>
    Effect.gen(function* () {
      const provider = OpenAI.openai({ apiKey: "sk-provider" })
      const embedReq = yield* capture(
        ai.embed({
          model: provider.embedding("text-embedding-3-small"),
          values: ["hello"],
          http: {
            headers: {
              Authorization: "Bearer embed-caller",
              "Content-Type": "application/vnd.test+json",
            },
          },
        }),
      )
      expect(embedReq.headers.get("authorization")).toBe("Bearer embed-caller")
      expect(embedReq.headers.get("content-type")).toBe("application/vnd.test+json")

      const transcribeReq = yield* capture(
        ai.transcription.generate({
          model: provider.transcription("whisper-1"),
          audio: Media.bytes(new Uint8Array([1, 2, 3]), "audio/wav"),
          http: {
            headers: {
              Authorization: "Bearer audio-caller",
              "Content-Type": "application/json",
            },
          },
        }),
      )
      expect(transcribeReq.headers.get("authorization")).toBe("Bearer audio-caller")
      expect(transcribeReq.headers.get("content-type")).toMatch(/^multipart\/form-data;\s*boundary=/)
    }),
  )

  it.effect("keeps Bedrock SigV4 signing headers intact while letting caller override Bedrock bearer", () =>
    Effect.gen(function* () {
      const sigv4Model = AmazonBedrock.amazonBedrock({
        region: "us-east-1",
        auth: "sigv4",
        credentials: {
          region: "us-east-1",
          accessKeyId: "AKIAIOSFODNN7EXAMPLE",
          secretAccessKey: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
          sessionToken: "real-session-token",
        },
      }).model("anthropic.claude-sonnet-4-6")
      const signed = yield* capture(
        ai.generate({
          model: sigv4Model,
          prompt: "hi",
          http: {
            headers: {
              Authorization: "Bearer stale",
              "X-Amz-Date": "20200101T000000Z",
              "X-Amz-Security-Token": "stale-token",
              "Content-Type": "application/json; charset=utf-8",
              "X-Custom": "signed-value",
            },
          },
        }),
      )
      const auth = signed.headers.get("authorization") ?? ""
      expect(auth).toStartWith("AWS4-HMAC-SHA256 ")
      expect(auth).toContain("x-custom")
      expect(signed.headers.get("x-amz-date")).not.toBe("20200101T000000Z")
      expect(signed.headers.get("x-amz-security-token")).toBe("real-session-token")
      expect(signed.headers.get("content-type")).toBe("application/json; charset=utf-8")

      const bearerModel = AmazonBedrock.amazonBedrock({
        region: "us-east-1",
        apiKey: "bedrock-token",
      }).model("anthropic.claude-sonnet-4-6")
      const bearer = yield* capture(
        ai.generate({
          model: bearerModel,
          prompt: "hi",
          http: { headers: { Authorization: "Bearer caller-bedrock" } },
        }),
      )
      expect(bearer.headers.get("authorization")).toBe("Bearer caller-bedrock")
    }),
  )

  it.effect("preserves Azure authorization removal while letting caller Api-Key override api-key", () =>
    Effect.gen(function* () {
      const model = Azure.azure({ resourceName: "fixture", apiKey: "k1" }).model("gpt-5")
      const req = yield* capture(
        ai.generate({
          model,
          prompt: "hi",
          http: { headers: { Authorization: "Bearer stale", "Api-Key": "k-caller" } },
        }),
      )
      expect(req.headers.get("authorization")).toBeNull()
      expect(req.headers.get("api-key")).toBe("k-caller")
    }),
  )
})
