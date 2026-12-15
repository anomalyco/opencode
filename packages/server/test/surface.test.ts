import { expect, test } from "bun:test"
import { Surface } from "@opencode/core/experimental/surface"
import { WebSocket } from "@effect/platform-node-shared/NodeWS"
import { Effect } from "effect"
import { once } from "node:events"
import { listen } from "../src/handlers/experimental/surface"

function fixture() {
  const state = { now: 0, paused: false, inputs: 0 }
  const registry = new Surface.Registry(() => state.now)
  registry.register("a", "Board", {
    capabilities: {
      control_isolation: "surface",
      pointer: true,
      keyboard: true,
      resize: true,
      wheel: false,
      touch: false,
      ime: false,
      clipboard: false,
    },
    blackout(value) {
      state.paused = value
    },
    async frame() {
      return Uint8Array.of(1, 2, 3)
    },
    async input(_, active) {
      expect(state.paused && active()).toBe(true)
      state.inputs++
    },
  })
  return { registry, state }
}

test("audience, expiry, replay and concurrent admission", () => {
  const { registry, state } = fixture()
  const mint = () => registry.ticket("a", "one", [])!
  const open = (key: string, origin = "one") => registry.consume(key, origin, () => {})
  expect(registry.ticket("b", "one", [])).toBeUndefined()
  expect(open(mint(), "other")).toBeUndefined()
  const stale = mint()
  state.now += 30000
  expect(open(stale)).toBeUndefined()
  const key = mint()
  const rival = mint()
  const session = open(key)!
  expect(open(key)).toBeUndefined()
  expect(open(rival)).toBeUndefined()
  expect(mint()).toBeUndefined()
  session.stop()
})

async function control() {
  const { registry, state } = fixture()
  const messages: string[] = []
  const key = registry.ticket("a", "one", ["pointer", "resize"])!
  const session = registry.consume(key, "one", (data) => {
    if (typeof data === "string") messages.push(data)
  })!
  const send = (value: object) => session.receive(JSON.stringify(value))
  await session.capture()
  await send({ type: "presented", frame: 1 })
  await send({ type: "take" })
  const lease = JSON.parse(messages[0]).lease
  expect(state.paused).toBe(true)
  const input = {
    type: "input",
    generation: 1,
    seq: 1,
    lease,
    event: { kind: "pointer", action: "click", x: 0.1, y: 0.2 },
  }
  return { session, state, send, lease, input }
}
test("only explicit handback resumes the agent", async () => {
  const { send, lease, state, input } = await control()
  await send(input)
  expect(state.inputs).toBe(1)
  await send({ type: "release", lease })
  expect(state.paused).toBe(false)
  await expect(send({ ...input, seq: 2 })).rejects.toThrow()
})
test("disconnect, expiry and invalid input keep the blackout", async () => {
  for (const reason of ["disconnect", "expiry", "replay", "capability", "geometry", "lease"]) {
    const { send, session, state, input } = await control()
    await send(input)
    if (reason === "disconnect") session.stop()
    if (reason === "expiry") state.now += 10000
    const command = {
      ...input,
      seq: reason === "replay" ? 1 : 2,
      lease: reason === "lease" ? "wrong" : input.lease,
      generation: reason === "geometry" ? 2 : 1,
      event: reason === "capability" ? { kind: "keyboard", key: "a" } : input.event,
    }
    await expect(send(command)).rejects.toThrow()
    expect(state.inputs).toBe(1)
    expect(state.paused).toBe(true)
  }
})
test("authenticated exact-origin socket delivers frames and rejects replay", async () => {
  const { registry } = fixture()
  await Effect.runPromise(
    Effect.scoped(
      Effect.gen(function* () {
        const origin = yield* listen(registry, "secret", { host: "127.0.0.1", port: 0 })
        yield* Effect.promise(async () => {
          const base = origin + "/api/experimental/surface"
          const authorization = "Basic " + btoa("opencode:secret")
          const headers = { origin, authorization, "x-surface-id": "a", "x-surface-input": "pointer" }
          const post = (path: string, h: Record<string, string>) => fetch(base + path, { method: "POST", headers: h })
          expect((await post("/list", { origin })).status).toBe(403)
          expect((await post("/list?auth_token=x", headers)).status).toBe(403)
          expect((await post("/ticket", { ...headers, origin: "https://other.example" })).status).toBe(403)
          const response = await post("/ticket", headers)
          expect(response.status).toBe(200)
          const { ticket } = (await response.json()) as { ticket: string }
          const open = (site: string) =>
            new WebSocket(base.replace("http:", "ws:") + "/connect", ["surface.v1", ticket], { origin: site })
          await expect(once(open("https://other.example"), "open")).rejects.toThrow()
          const ws = open(origin)
          const [first] = await once(ws, "message")
          expect(JSON.parse(String(first)).capabilities.keyboard).toBe(false)
          const [frame] = await once(ws, "message")
          expect(Array.from(frame as Buffer)).toEqual([0, 0, 0, 1, 0, 0, 0, 1, 1, 2, 3])
          ws.send(JSON.stringify({ type: "presented", frame: 1 }))
          ws.send(JSON.stringify({ type: "take" }))
          const [grant] = await once(ws, "message")
          expect(JSON.parse(String(grant)).type).toBe("granted")
          ws.close()
          await once(ws, "close")
          await expect(once(open(origin), "open")).rejects.toThrow()
        })
      }),
    ),
  )
})

test("watch only denies takeover; input never grants control implicitly", async () => {
  for (const type of ["take", "input"]) {
    const { registry, state } = fixture()
    const session = registry.consume(registry.ticket("a", "one", [])!, "one", () => {})!
    await session.capture()
    await session.receive('{"type":"presented","frame":1}')
    const request =
      type === "take" ? { type } : { type, lease: "fake", generation: 1, seq: 1, event: { kind: "keyboard", key: "z" } }
    await expect(session.receive(JSON.stringify(request))).rejects.toThrow()
    expect(state.inputs).toBe(0)
    expect(state.paused).toBe(false)
  }
})

test("resize requires presentation of new geometry even when pixels match", async () => {
  const { session, send, state, input, lease } = await control()
  state.now = 9000
  await send({ type: "renew", lease })
  state.now = 15000
  await send({ ...input, event: { kind: "resize", width: 400, height: 600 } })
  await session.capture()
  await send({ type: "presented", frame: 2 })
  await send({ ...input, seq: 2, generation: 2 })
  await expect(send({ ...input, seq: 3 })).rejects.toThrow()
  expect(state.inputs).toBe(2)
})

test("a queued input loses authority immediately on disconnect", async () => {
  const { session, state, input, send } = await control()
  const pending = send(input)
  session.stop()
  await expect(pending).rejects.toThrow()
  expect(state.inputs).toBe(0)
  expect(state.paused).toBe(true)
})

test("a stalled presentation terminates without accumulating images", async () => {
  const { registry, state } = fixture()
  const frames: Uint8Array[] = []
  const session = registry.consume(registry.ticket("a", "one", [])!, "one", (data) => {
    if (typeof data !== "string") frames.push(data)
  })!
  await session.capture()
  await session.capture()
  expect(frames.length).toBe(1)
  state.now = 10000
  expect(session.live()).toBe(false)
  session.stop()
})
