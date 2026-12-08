import { describe, expect, test } from "bun:test"
import { OpencodeBatches } from "@opencode/core/plugin/provider/opencode-batches"
import { Effect } from "effect"
import { HttpClient, type HttpClientRequest, HttpClientResponse } from "effect/http"

const console = Effect.succeed({ server: "https://opencode.ai/console", headers: { authorization: "Bearer sk-test" } })

/** A backend whose Console answers `respond(method path)`, recording each call. */
const backend = (respond: (call: string, body: unknown) => Response) => {
  const calls: Array<{ call: string; body: unknown }> = []
  const http = HttpClient.make((request: HttpClientRequest.HttpClientRequest) =>
    Effect.sync(() => {
      const url = new URL(request.url)
      const call = `${request.method} ${url.pathname}${url.search}`
      const body =
        request.body._tag === "Uint8Array" ? JSON.parse(new TextDecoder().decode(request.body.body)) : undefined
      calls.push({ call, body })
      return HttpClientResponse.fromWeb(request, respond(call, body))
    }),
  )
  return { calls, backend: OpencodeBatches.backend(http, console) }
}

const completion = (content: string | null, finish = "stop") => ({
  object: "chat.completion",
  choices: [{ index: 0, message: { role: "assistant", content }, finish_reason: finish }],
})

describe("OpencodeBatches", () => {
  test("submits each call as a Chat Completions request on the Console Batch API, its schema as a JSON Schema format", async () => {
    const { calls, backend: batches } = backend(() => Response.json({ id: "batch_1" }, { status: 202 }))
    const submitted = await Effect.runPromise(
      batches.submit({
        model: "claude-haiku-5-5",
        requests: [
          { customID: "a", prompt: "Classify: broke", system: "One word.", maxOutputTokens: 4096 },
          { customID: "b", prompt: "Classify: fine", schema: { type: "object" }, maxOutputTokens: 512 },
        ],
      }),
    )
    expect(submitted).toEqual({ id: "batch_1" })
    expect(calls).toEqual([
      {
        call: "POST /inference/v1/batches",
        body: {
          endpoint: "/v1/chat/completions",
          model: "claude-haiku-5-5",
          requests: [
            {
              custom_id: "a",
              body: {
                messages: [
                  { role: "system", content: "One word." },
                  { role: "user", content: "Classify: broke" },
                ],
                max_completion_tokens: 4096,
              },
            },
            {
              custom_id: "b",
              body: {
                messages: [{ role: "user", content: "Classify: fine" }],
                max_completion_tokens: 512,
                response_format: { type: "json_schema", json_schema: { name: "output", schema: { type: "object" } } },
              },
            },
          ],
        },
      },
    ])
  })

  test("fails with the Console's own words, marking a balance or open-batch refusal as a limit", async () => {
    const { backend: broke } = backend(() =>
      Response.json({ error: { code: 402, message: "This batch is estimated to cost up to $64.00" } }, { status: 402 }),
    )
    const { backend: unbatched } = backend(() =>
      Response.json(
        { error: { code: 400, message: "Model gpt-x has no batch price, so it can't be batched." } },
        { status: 400 },
      ),
    )
    const request = { model: "m", requests: [{ customID: "a", prompt: "x", maxOutputTokens: 1 }] }
    const failure = (exit: Effect.Effect<unknown, { readonly message: string; readonly limit: boolean }>) =>
      Effect.runPromise(Effect.flip(exit))
    expect(await failure(broke.submit(request))).toMatchObject({
      message: "This batch is estimated to cost up to $64.00",
      limit: true,
    })
    expect(await failure(unbatched.submit(request))).toMatchObject({
      message: "Model gpt-x has no batch price, so it can't be batched.",
      limit: false,
    })
  })

  test("marks a 5xx or 429 while reading a running batch as worth retrying, not as a limit", async () => {
    const { backend: busy } = backend(() =>
      Response.json({ error: { code: 429, message: "Too many requests" } }, { status: 429 }),
    )
    const { backend: down } = backend(() => new Response("upstream down", { status: 503 }))
    const flip = (exit: Effect.Effect<unknown, { readonly limit: boolean; readonly retryable?: boolean }>) =>
      Effect.runPromise(Effect.flip(exit))
    expect(await flip(busy.status("batch_1"))).toMatchObject({ limit: false, retryable: true })
    expect(await flip(down.results("batch_1"))).toMatchObject({ limit: false, retryable: true })
  })

  test("waits on the first results page's 409, then reads every page of results", async () => {
    let ready = false
    const { calls, backend: batches } = backend((call) => {
      if (!ready) return Response.json({ error: { code: 409, message: "not ready" } }, { status: 409 })
      if (call.includes("cursor=next"))
        return Response.json({
          object: "list",
          data: [{ custom_id: "c", response: completion(null, "length") }],
          has_more: false,
          next_cursor: null,
        })
      return Response.json({
        object: "list",
        data: [
          { custom_id: "a", response: completion("broken") },
          { custom_id: "b", error: { code: "cancelled", message: "The batch was cancelled before this request ran" } },
        ],
        has_more: true,
        next_cursor: "next",
      })
    })
    expect(await Effect.runPromise(batches.status("batch_1"))).toEqual({ ended: false })
    ready = true
    expect(await Effect.runPromise(batches.status("batch_1"))).toEqual({ ended: true })
    expect(await Effect.runPromise(batches.results("batch_1"))).toEqual([
      { customID: "a", text: "broken" },
      { customID: "b", error: "The batch was cancelled before this request ran" },
      { customID: "c", error: "The answer ran out of output tokens before it started" },
    ])
    expect(calls.map((call) => call.call)).toEqual([
      "GET /inference/v1/batches/batch_1/results?limit=1",
      "GET /inference/v1/batches/batch_1/results?limit=1",
      "GET /inference/v1/batches/batch_1/results?limit=1000",
      "GET /inference/v1/batches/batch_1/results?limit=1000&cursor=next",
    ])
  })

  test("finds the Batch API beside the Console a sign-in names", () => {
    expect(OpencodeBatches.root("https://opencode.ai/console")).toBe("https://opencode.ai/inference/v1")
    expect(OpencodeBatches.root("https://dev.opencode.ai/console")).toBe("https://dev.opencode.ai/inference/v1")
  })
})
