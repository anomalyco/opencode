import { describe, expect, test } from "bun:test"
import { Client } from "@modelcontextprotocol/client"
import { fromJsonSchema, McpServer } from "@modelcontextprotocol/server"
import { McpSocketClient } from "@opencode/core/mcp/socket-client"
import { absurd } from "effect"
import FastCheck from "fast-check"

// What a socket transport does with any interleaving of frames, starts, sends, closes and socket ends, against a model:
// frames are delivered once each, in arrival order, from start until the transport closes; onclose fires once; the
// socket is closed with 1000 only by close(); and sends and starts fail unless the transport is in a state to take them.
// What a delivered frame makes its handler do: nothing, deliver another frame, or end the socket.
type Then = "Nothing" | "Frame" | "End"
type Op =
  | { readonly _tag: "Frame"; readonly valid: boolean; readonly then: Then }
  | { readonly _tag: "Start" | "Send" | "Close" | "End" }
type Phase = { readonly _tag: "Ready" } | { readonly _tag: "Open" } | { readonly _tag: "Closed" }

const op: FastCheck.Arbitrary<Op> = FastCheck.oneof(
  FastCheck.record({
    _tag: FastCheck.constant("Frame" as const),
    valid: FastCheck.boolean(),
    then: FastCheck.constantFrom<Then>("Nothing", "Frame", "End"),
  }),
  FastCheck.record({
    _tag: FastCheck.constantFrom("Start" as const, "Send" as const, "Close" as const, "End" as const),
  }),
)

const react = (then: Then, actions: { readonly frame: () => void; readonly end: () => void }) => {
  switch (then) {
    case "Nothing":
      return
    case "Frame":
      return actions.frame()
    case "End":
      return actions.end()
    default:
      return absurd<void>(then)
  }
}

describe("McpSocketClient", () => {
  test("delivers, sends and closes as the model says for any sequence", () =>
    FastCheck.assert(
      FastCheck.asyncProperty(FastCheck.array(op, { maxLength: 20 }), async (ops) => {
        const socket: { sent: string[]; closed: Array<number | undefined> } = { sent: [], closed: [] }
        const transport = McpSocketClient.make({
          send: (text) => void socket.sent.push(text),
          close: (code) => void socket.closed.push(code),
        })
        const seen: { messages: number[]; errors: number; closes: number } = { messages: [], errors: 0, closes: 0 }
        // What each frame asks the transport to do once it is delivered, by id.
        const after = new Map<number, Then>()
        let next = 0
        const frame = (valid: boolean, then: Then) => {
          const id = next++
          after.set(id, then)
          transport.deliver(valid ? JSON.stringify({ jsonrpc: "2.0", id, method: "ping" }) : "not json")
        }
        transport.onmessage = (message) => {
          const id = "id" in message ? Number(message.id) : -1
          seen.messages.push(id)
          react(after.get(id) ?? "Nothing", { frame: () => frame(true, "Nothing"), end: () => transport.ended() })
        }
        transport.onerror = () => void seen.errors++
        transport.onclose = () => void seen.closes++

        type Item = { readonly id: number; readonly valid: boolean; readonly then: Then }
        const model: {
          phase: Phase
          next: number
          queue: Item[]
          flushing: boolean
          delivered: number[]
          errors: number
          closes: number
          closed: number[]
          sent: number
        } = {
          phase: { _tag: "Ready" },
          next: 0,
          queue: [],
          flushing: false,
          delivered: [],
          errors: 0,
          closes: 0,
          closed: [],
          sent: 0,
        }
        const arrive = (valid: boolean, then: Then) => {
          const item = { id: model.next++, valid, then }
          if (model.phase._tag === "Closed") return
          model.queue.push(item)
          if (model.phase._tag === "Open") flush()
        }
        const flush = () => {
          if (model.flushing) return
          model.flushing = true
          for (
            let item = model.queue.shift();
            item;
            item = model.phase._tag === "Open" ? model.queue.shift() : undefined
          ) {
            if (!item.valid) {
              model.errors++
              continue
            }
            model.delivered.push(item.id)
            react(item.then, { frame: () => arrive(true, "Nothing"), end })
          }
          model.flushing = false
        }
        const end = () => {
          if (model.phase._tag === "Closed") return
          model.phase = { _tag: "Closed" }
          model.queue = []
          model.closes++
        }

        for (const step of ops) {
          switch (step._tag) {
            case "Frame":
              arrive(step.valid, step.then)
              frame(step.valid, step.then)
              break
            case "End":
              end()
              transport.ended()
              break
            case "Send": {
              const sent = await transport.send({ jsonrpc: "2.0", id: "out", method: "ping" }).then(
                () => true,
                () => false,
              )
              expect(sent).toBe(model.phase._tag === "Open")
              if (sent) model.sent++
              break
            }
            case "Close":
              if (model.phase._tag !== "Closed") model.closed.push(1000)
              end()
              await transport.close()
              break
            case "Start": {
              const ready = model.phase._tag === "Ready"
              if (ready) {
                model.phase = { _tag: "Open" }
                flush()
              }
              const started = await transport.start().then(
                () => true,
                () => false,
              )
              expect(started).toBe(ready)
              break
            }
            default:
              absurd(step)
          }
        }
        expect(seen.messages).toEqual(model.delivered)
        expect(seen.errors).toBe(model.errors)
        expect(seen.closes).toBe(model.closes)
        expect(socket.closed).toEqual(model.closed)
        expect(socket.sent).toHaveLength(model.sent)
      }),
      { numRuns: 300, seed: 60694 },
    ))

  test("carries an MCP session between the SDK client and server", async () => {
    // Two transports wired back to back stand in for the two ends of one WebSocket.
    const ends: { client?: McpSocketClient.SocketTransport; server?: McpSocketClient.SocketTransport } = {}
    const link = (peer: () => McpSocketClient.SocketTransport | undefined) => ({
      send: (text: string) => queueMicrotask(() => peer()?.deliver(text)),
      close: () => queueMicrotask(() => peer()?.ended()),
    })
    ends.client = McpSocketClient.make(link(() => ends.server))
    ends.server = McpSocketClient.make(link(() => ends.client))

    const server = new McpServer({ name: "app", version: "1.0.0" })
    server.registerTool(
      "echo",
      {
        description: "Echo text",
        inputSchema: fromJsonSchema<{ text: string }>({
          type: "object",
          properties: { text: { type: "string" } },
          required: ["text"],
        }),
      },
      async (input) => ({ content: [{ type: "text", text: `echo: ${input.text}` }] }),
    )
    const client = new Client({ name: "opencode", version: "1.0.0" })
    const closed = Promise.withResolvers<void>()
    server.server.onclose = () => closed.resolve()
    await Promise.all([server.connect(ends.server), client.connect(ends.client)])

    const listed = await client.listTools()
    expect(listed.tools.map((tool) => tool.name)).toEqual(["echo"])
    expect(await client.callTool({ name: "echo", arguments: { text: "hi" } })).toMatchObject({
      content: [{ type: "text", text: "echo: hi" }],
    })

    await client.close()
    await closed.promise
  })
})
