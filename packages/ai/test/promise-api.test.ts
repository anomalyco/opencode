import { describe, expect, test } from "bun:test"
import { ChatCompletions } from "@opencode/ai/apis"
import { AIError, Api, ai, InvalidRequestError, Message, Provider, StreamEvent, type LLMRequest } from "@opencode/ai"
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
    const refusal = new AIError({ reason: new InvalidRequestError({ message: "refused by middleware" }) })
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
    const seen: Array<LLMRequest> = []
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
    expect(request.messages[3]!.content[0]).toMatchObject({ type: "tool-result", name: "crm_lookup" })
  })

  test("classify what an Api.make generator throws: the failure its fetch saw, a failed Response, a network error, or its message", async () => {
    const seen: Array<number> = []
    // oxlint-disable-next-line require-yield
    const limited = custom(async function* (_request, { fetch }) {
      const response = await fetch("https://custom.test")
      seen.push(response.status)
      throw Object.assign(new Error(`SDK error ${response.status}`), { status: response.status })
    })
    const body = JSON.stringify({ error: { message: "Slow down" } })
    await expect(
      ai.text(
        { model: limited, prompt: "hi" },
        { middleware: async () => new Response(body, { status: 429, headers: { "retry-after": "2" } }) },
      ),
    ).rejects.toMatchObject({ reason: { _tag: "RateLimit", message: "Slow down", retryAfterMs: 2000 } })
    expect(seen).toEqual([429])
    const unreachable = custom(async function* (_request, { fetch }) {
      await fetch("https://custom.test").catch((cause: unknown) => {
        throw new Error("SDK could not connect", { cause })
      })
      yield StreamEvent.finish({ reason: "stop" })
    })
    await expect(
      ai.text(
        { model: unreachable, prompt: "hi" },
        {
          middleware: async () => {
            throw Object.assign(new Error("connect ECONNREFUSED"), { code: "ECONNREFUSED" })
          },
        },
      ),
    ).rejects.toMatchObject({ reason: { _tag: "Transport", code: "ECONNREFUSED" } })
    // oxlint-disable-next-line require-yield
    const rejected = custom(async function* () {
      throw new Response(body, { status: 429, headers: { "retry-after": "2" } })
    })
    await expect(ai.text({ model: rejected, prompt: "hi" })).rejects.toMatchObject({
      reason: { _tag: "RateLimit", message: "Slow down", retryAfterMs: 2000, http: { status: 429 } },
    })
    // oxlint-disable-next-line require-yield
    const reset = custom(async function* () {
      throw Object.assign(new Error("read ECONNRESET"), { code: "ECONNRESET" })
    })
    await expect(ai.text({ model: reset, prompt: "hi" })).rejects.toMatchObject({
      reason: { _tag: "Transport", code: "ECONNRESET", operation: "request" },
    })
    // oxlint-disable-next-line require-yield
    const throwing = custom(async function* () {
      throw new Error("boom")
    })
    await expect(ai.text({ model: throwing, prompt: "hi" })).rejects.toMatchObject({
      reason: { _tag: "UnknownProvider", message: "boom" },
    })
  })

  test("forget a failed response once a later request succeeds, and never relabel an unrelated error", async () => {
    const statuses = [429, 200]
    const retried = custom(async function* (_request, { fetch }) {
      // An SDK retrying a rate limit on its own, then failing for a reason of its own.
      await fetch("https://custom.test")
      await fetch("https://custom.test")
      yield StreamEvent.textDelta({ id: "text-0", text: "partial" })
      throw new Error("schema validation failed")
    })
    const middleware = async () =>
      new Response(JSON.stringify({ error: { message: "Slow down" } }), {
        status: statuses.shift() ?? 200,
        headers: { "retry-after": "2" },
      })
    await expect(ai.text({ model: retried, prompt: "hi" }, { middleware })).rejects.toMatchObject({
      reason: { _tag: "UnknownProvider", message: "schema validation failed" },
    })
    // oxlint-disable-next-line require-yield
    const unrelated = custom(async function* (_request, { fetch }) {
      await fetch("https://custom.test")
      throw new Error("adapter bug")
    })
    statuses.push(429)
    await expect(ai.text({ model: unrelated, prompt: "hi" }, { middleware })).rejects.toMatchObject({
      reason: { _tag: "UnknownProvider", message: "adapter bug" },
    })
  })
})
