import { expect, test } from "bun:test"
import { Effect, Schema, Stream } from "effect"
import { HttpClient, HttpClientResponse } from "effect/http"
import { OpenCode } from "../src/effect/client"
import { make } from "../src/promise/client"

const definition = {
  id: "example",
  methods: {},
  events: { tick: { schema: Schema.toStandardSchemaV1(Schema.Struct({ value: Schema.Number })) } },
}
const tickType = "rpc.example.tick"
const otherType = "rpc.example.other"
const baseUrl = "http://localhost:3000"
const event = (type: string, value: number) => ({
  id: `evt_${value}`,
  created: 1,
  type,
  location: { directory: "/repo" },
  data: { value },
})

async function subscriptions(kind: "Promise" | "Effect", response: Response) {
  if (kind === "Promise") {
    const client = make({ baseUrl, fetch: async () => response })
    return {
      rpc: client.rpc(definition).events.subscribe("tick"),
      observed: client.event.subscribe({ types: [tickType] }),
    }
  }
  const client = await OpenCode.make({ baseUrl }).pipe(
    Effect.provideService(
      HttpClient.HttpClient,
      HttpClient.make((request) => Effect.succeed(HttpClientResponse.fromWeb(request, response))),
    ),
    Effect.runPromise,
  )
  return {
    rpc: Stream.toAsyncIterable(client.rpc(definition).events.subscribe("tick")),
    observed: Stream.toAsyncIterable(client.event.subscribe({ types: [tickType] })),
  }
}

test.each(["Promise", "Effect"] as const)("%s RPC events only buffer the subscribed type", async (kind) => {
  let controller!: ReadableStreamDefaultController<Uint8Array>
  const stream = new ReadableStream<Uint8Array>({
    start(value) {
      controller = value
    },
  })
  const encoder = new TextEncoder()
  const push = (events: ReturnType<typeof event>[]) =>
    controller.enqueue(encoder.encode(events.map((item) => `data: ${JSON.stringify(item)}\n\n`).join("")))
  const source = await subscriptions(kind, new Response(stream, { headers: { "content-type": "text/event-stream" } }))
  const rpc = source.rpc[Symbol.asyncIterator]()
  const observed = source.observed[Symbol.asyncIterator]()
  try {
    const first = Promise.all([rpc.next(), observed.next()])
    const initial = event(tickType, 0)
    push([initial])
    expect((await first).map((item) => item.value)).toEqual([initial, initial])

    // The other subscriber witnesses the entire batch before the RPC iterator resumes.
    const next = observed.next()
    const tick = event(tickType, 4_098)
    push([...Array.from({ length: 4_097 }, (_, index) => event(otherType, index + 1)), tick])
    expect((await next).value).toEqual(tick)
    expect(await rpc.next()).toEqual({ done: false, value: tick })
  } finally {
    await Promise.all([rpc.return?.(), observed.return?.()])
  }
})
