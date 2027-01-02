import { describe, expect, test } from "bun:test"
import { ChatCompletions } from "@opencode/ai/apis"
import {
  AIError,
  Api,
  ai,
  Message,
  Provider,
  Secret,
  StreamEvent,
  ToolResultPart,
  ToolResultValue,
  type TextRequest,
} from "@opencode/ai"
import { sseEvents } from "./lib/sse.js"

const custom = (stream: Api.StreamFunction) =>
  Provider.make({ id: "custom", apis: { language: Api.make({ name: "custom", kind: "language", stream }) } })().model(
    "m1",
  )

describe("custom providers from the Promise entry", () => {
  test("serve a built-in API on the caller's host", async () => {
    const host = Provider.make({
      id: "my-host",
      baseURL: "https://llm.test/v1",
      auth: Provider.apiKey("MY_HOST_API_KEY"),
      apis: { language: ChatCompletions },
    })
    const seen: Array<string> = []
    const text = await ai.text(
      { model: host({ apiKey: "secret" }).model("my-model"), prompt: "Hello" },
      {
        middleware: async (request) => {
          seen.push(`${request.url} ${request.headers.get("authorization")}`)
          return new Response(
            sseEvents({ choices: [{ delta: { content: "Hi" } }] }, { choices: [{ delta: {}, finish_reason: "stop" }] }),
            { headers: { "content-type": "text/event-stream" } },
          )
        },
      },
    )
    expect(text).toBe("Hi")
    expect(seen).toEqual(["https://llm.test/v1/chat/completions Bearer secret"])
  })

  test("serve an Api.make generator, sending its fetch through the caller's middleware", async () => {
    const echo = Api.make({
      name: "echo",
      kind: "language",
      async *stream(request, { fetch }) {
        const response = await fetch("https://echo.example/v1/answer", {
          method: "POST",
          body: JSON.stringify({ model: request.model.id, messages: request.messages.length }),
        })
        yield StreamEvent.textDelta({ id: "text-0", text: await response.text() })
        yield StreamEvent.finish({ reason: "stop" })
      },
    })
    const seen: Array<string> = []
    const text = await ai.text(
      { model: Provider.make({ id: "custom", apis: { language: echo } })().model("v1"), prompt: "hi" },
      {
        middleware: async (request) => {
          seen.push(`${request.method} ${request.url} ${await request.text()}`)
          return new Response("answer")
        },
      },
    )
    expect(text).toBe("answer")
    expect(seen).toEqual(['POST https://echo.example/v1/answer {"model":"v1","messages":1}'])
  })

  test("keep a middleware's AIError and an aborted fetch's reason as they are", async () => {
    const host = Provider.make({
      id: "my-host",
      baseURL: "https://llm.test/v1",
      auth: Provider.apiKey("MY_HOST_API_KEY"),
      apis: { language: ChatCompletions },
    })
    const refusal = new AIError({ reason: new AIError.InvalidRequest({ message: "refused by middleware" }) })
    const refused = await ai
      .text(
        { model: host({ apiKey: "secret" }).model("my-model"), prompt: "Hello" },
        {
          middleware: async () => {
            throw refusal
          },
        },
      )
      .catch((error: unknown) => error)
    expect(refused).toBe(refusal)

    const reason = new Error("stopped by the API")
    const aborting = custom(async function* (_request, { fetch }) {
      const controller = new AbortController()
      const pending = fetch("https://aborting.test", { signal: controller.signal })
      controller.abort(reason)
      const thrown = await pending.then(
        () => undefined,
        (error: unknown) => error,
      )
      yield StreamEvent.textDelta({ id: "text-0", text: thrown === reason ? "reason" : String(thrown) })
      yield StreamEvent.finish({ reason: "stop" })
    })
    const text = await ai.text(
      { model: aborting, prompt: "hi" },
      {
        middleware: (request) =>
          new Promise((_, reject) => request.signal.addEventListener("abort", () => reject(request.signal.reason))),
      },
    )
    expect(text).toBe("reason")
  })

  test("hand an Api.make generator a normalized request", async () => {
    const seen: Array<TextRequest> = []
    const model = custom(async function* (request) {
      seen.push(request)
      yield StreamEvent.toolCallText({ id: "c2", name: "crm_lookup", input: '{"q":1}' })
      yield StreamEvent.finish({ reason: "tool-calls" })
    })
    const response = await ai.generate({
      model,
      messages: [
        Message.user("hi"),
        Message.system("Be <brief>"),
        Message.tools({ add: [{ name: "late", description: "Late", inputSchema: { type: "object" } }] }),
        Message.assistant([{ type: "tool-call", id: "c1", name: "lookup", namespace: "crm", input: {} }]),
        Message.tool({ id: "c1", name: "lookup", namespace: "crm", result: "ok" }),
      ],
      tools: [{ type: "namespace", name: "crm", tools: [{ name: "lookup", description: "Look up", inputSchema: {} }] }],
      toolChoice: { type: "tool", name: "crm.lookup" },
    })
    expect(response.message.content).toMatchObject([
      { type: "tool-call", id: "c2", name: "crm_lookup", input: { q: 1 } },
    ])
    const request = seen[0]!
    expect(request.tools.map((tool) => tool.name)).toEqual(["crm_lookup", "late"])
    expect(request.toolChoice).toEqual({ type: "tool", name: "crm_lookup" })
    expect(request.messages.map((message) => message.role)).toEqual(["user", "user", "assistant", "tool"])
    expect(request.messages[1]!.content).toEqual([
      { type: "text", text: "<system-update>\nBe &lt;brief&gt;\n</system-update>" },
    ])
    expect(request.messages[2]!.content[0]).toMatchObject({ type: "tool-call", name: "crm_lookup" })
    expect(request.messages[3]!.content[0]).toMatchObject({
      type: "tool-result",
      name: "crm_lookup",
      result: { type: "text", value: "ok" },
    })
  })

  test("builds tool results with string text defaults, explicit json, and grouped arrays", () => {
    expect(ToolResultValue.make("22°C and clear")).toEqual({ type: "text", value: "22°C and clear" })
    expect(ToolResultValue.make({ temperature: 22 })).toEqual({ type: "json", value: { temperature: 22 } })
    expect(ToolResultValue.make("22°C and clear", "json")).toEqual({ type: "json", value: "22°C and clear" })

    const text = Message.tool({ id: "c1", name: "weather", result: "22°C and clear" })
    const json = Message.tool({ id: "c2", name: "weather", result: { temperature: 22 } })
    const explicitJson = Message.tool({
      id: "c3",
      name: "weather",
      result: "22°C and clear",
      resultType: "json",
    })
    const part = ToolResultPart.make({ id: "c4", name: "weather", result: "18°C and breezy" })

    expect(text.content).toEqual([
      { type: "tool-result", id: "c1", name: "weather", result: { type: "text", value: "22°C and clear" } },
    ])
    expect(json.content).toEqual([
      { type: "tool-result", id: "c2", name: "weather", result: { type: "json", value: { temperature: 22 } } },
    ])
    expect(explicitJson.content).toEqual([
      { type: "tool-result", id: "c3", name: "weather", result: { type: "json", value: "22°C and clear" } },
    ])

    const grouped = Message.tool([
      { id: "c1", name: "weather", result: "22°C and clear" },
      { id: "c2", name: "weather", result: { temperature: 22 } },
      { id: "c3", name: "weather", result: "22°C and clear", resultType: "json" },
      part,
    ])
    expect(grouped.role).toBe("tool")
    expect(grouped.content).toEqual([text.content[0], json.content[0], explicitJson.content[0], part])
  })

  test("hand an Api.make generator every response from its fetch, a failed status included", async () => {
    const model = custom(async function* (_request, { fetch }) {
      const response = await fetch("https://custom.test")
      yield StreamEvent.textDelta({ id: "text-0", text: `${response.status} ${await response.text()}` })
      yield StreamEvent.finish({ reason: "stop" })
    })
    const text = await ai.text(
      { model, prompt: "hi" },
      { middleware: async () => new Response("Slow down", { status: 429 }) },
    )
    expect(text).toBe("429 Slow down")
  })

  test("classify what an Api.make generator throws", async () => {
    const refusal = new AIError({ reason: new AIError.InvalidRequest({ message: "refused by middleware" }) })
    // What its fetch threw, here as an SDK error's cause, keeps its own failure.
    const wrapped = custom(async function* (_request, { fetch }) {
      await fetch("https://custom.test").catch((cause: unknown) => {
        throw new Error("SDK could not connect", { cause })
      })
      yield StreamEvent.finish({ reason: "stop" })
    })
    const refused = await ai
      .text(
        { model: wrapped, prompt: "hi" },
        {
          middleware: async () => {
            throw refusal
          },
        },
      )
      .catch((error: unknown) => error)
    expect(refused).toBe(refusal)
    // oxlint-disable-next-line require-yield
    const failing = custom(async function* () {
      throw refusal
    })
    expect(await ai.text({ model: failing, prompt: "hi" }).catch((error: unknown) => error)).toBe(refusal)
    // oxlint-disable-next-line require-yield
    const rejected = custom(async function* () {
      throw new Response(JSON.stringify({ error: { message: "Slow down" } }), {
        status: 429,
        headers: { "retry-after": "2" },
      })
    })
    await expect(ai.text({ model: rejected, prompt: "hi" }, { retry: false })).rejects.toMatchObject({
      reason: { _tag: "RateLimit", message: "Slow down", retryAfterMs: 2000, http: { status: 429 } },
    })
    // oxlint-disable-next-line require-yield
    const reset = custom(async function* () {
      throw Object.assign(new Error("read ECONNRESET"), { code: "ECONNRESET" })
    })
    await expect(ai.text({ model: reset, prompt: "hi" }, { retry: false })).rejects.toMatchObject({
      reason: { _tag: "Network", code: "ECONNRESET", operation: "request" },
    })
    const stalled = custom(async function* () {
      yield StreamEvent.textDelta({ id: "partial", text: "partial" })
      const cause = Object.assign(new Error("Body Timeout Error"), { code: "UND_ERR_BODY_TIMEOUT" })
      throw new TypeError("terminated", { cause })
    })
    await expect(ai.text({ model: stalled, prompt: "hi" })).rejects.toMatchObject({
      reason: { _tag: "Timeout", operation: "read", message: "UND_ERR_BODY_TIMEOUT: Body Timeout Error" },
    })
    // oxlint-disable-next-line require-yield
    const throwing = custom(async function* () {
      throw new Error("boom")
    })
    await expect(ai.text({ model: throwing, prompt: "hi" }, { retry: false })).rejects.toMatchObject({
      reason: { _tag: "Provider", problem: "unknown", message: "boom" },
    })
  })

  describe("Api.make context.apiKey", () => {
    const capture = Api.make({
      name: "capture",
      kind: "language",
      async *stream(_request, context) {
        if (context.apiKey !== undefined) yield StreamEvent.textDelta({ id: "text-0", text: context.apiKey })
        yield StreamEvent.finish({ reason: "stop" })
      },
    })
    const bare = Provider.make({ id: "bare", apis: { language: capture } })
    const keyed = Provider.make({
      id: "keyed",
      auth: Provider.apiKey("OPENCODE_AI_TEST_CUSTOM_KEY", { authToken: true }),
      apis: { language: capture },
    })

    test("passes provider-level keys, Secret values, and per-request overrides", async () => {
      expect(await ai.text({ model: bare({ apiKey: "sk-bare" }).model("m"), prompt: "hi" })).toBe("sk-bare")
      expect(await ai.text({ model: keyed({ apiKey: "sk-keyed" }).model("m"), prompt: "hi" })).toBe("sk-keyed")
      expect(await ai.text({ model: keyed({ apiKey: Secret.make("sk-secret") }).model("m"), prompt: "hi" })).toBe(
        "sk-secret",
      )
      expect(
        await ai.text({ model: keyed({ apiKey: "sk-provider" }).model("m"), prompt: "hi", apiKey: "sk-request" }),
      ).toBe("sk-request")
      expect(
        await ai.text({
          model: keyed({ apiKey: "sk-provider" }).model("m"),
          prompt: "hi",
          apiKey: Secret.make("sk-request-secret"),
        }),
      ).toBe("sk-request-secret")
    })

    test("reads env defaults per call and passes undefined when unset", async () => {
      const previous = process.env.OPENCODE_AI_TEST_CUSTOM_KEY
      try {
        process.env.OPENCODE_AI_TEST_CUSTOM_KEY = "sk-env"
        expect(await ai.text({ model: keyed().model("m"), prompt: "hi" })).toBe("sk-env")
        const events = await Array.fromAsync(ai.stream({ model: keyed().model("m"), prompt: "hi" }))
        expect(events[0]).toMatchObject({ type: "text-delta", text: "sk-env" })

        delete process.env.OPENCODE_AI_TEST_CUSTOM_KEY
        const unset = await ai.generate({ model: keyed().model("m"), prompt: "hi" })
        expect(unset.message.content).toEqual([])
      } finally {
        if (previous === undefined) delete process.env.OPENCODE_AI_TEST_CUSTOM_KEY
        if (previous !== undefined) process.env.OPENCODE_AI_TEST_CUSTOM_KEY = previous
      }
    })

    test("fails with Authentication on an empty or redacted explicit key", async () => {
      const emptyModel = { ...bare().model("m"), auth: { type: "key" as const, key: Secret.make("") } }
      await expect(ai.text({ model: emptyModel, prompt: "hi" })).rejects.toMatchObject({
        reason: { _tag: "Authentication" },
      })
      await expect(ai.text({ model: keyed({ apiKey: "<redacted>" }).model("m"), prompt: "hi" })).rejects.toMatchObject({
        reason: { _tag: "Authentication" },
      })
      await expect(
        ai.text({ model: keyed({ apiKey: "sk-provider" }).model("m"), prompt: "hi", apiKey: "" }),
      ).rejects.toMatchObject({ reason: { _tag: "Authentication" } })
      await expect(
        ai.text({ model: keyed({ apiKey: "sk-provider" }).model("m"), prompt: "hi", apiKey: "<redacted>" }),
      ).rejects.toMatchObject({ reason: { _tag: "Authentication" } })
    })

    test("leaves keyless and non-key auth undefined", async () => {
      expect(await ai.text({ model: bare().model("m"), prompt: "hi" })).toBe("")
      expect(await ai.text({ model: keyed({ apiKey: false }).model("m"), prompt: "hi" })).toBe("")
      expect(
        await ai.text({
          model: keyed({ authToken: "bearer-token" } as Provider.Settings & Provider.AuthTokenSettings).model("m"),
          prompt: "hi",
        }),
      ).toBe("")
      expect(await ai.text({ model: { ...bare().model("m"), auth: { type: "custom" } }, prompt: "hi" })).toBe("")
    })
  })
})
