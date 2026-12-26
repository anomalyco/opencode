import { expect } from "bun:test"
import { Effect, Fiber, Queue, Stream } from "effect"
import { TestClock } from "effect/testing"
import { Environment } from "@opencode/core/environment/index"
import { USES_CONTROL_DEADLINE } from "@opencode/core/machine/driver"
import { Machine } from "@opencode/core/machine/index"
import { it } from "./lib/effect"

it.effect("reports unanswered peer link setup and cleanup instead of waiting forever", () =>
  Effect.gen(function* () {
    const machine = Machine.make(Environment.ID.make("gpu"))
    yield* Effect.forkChild(
      machine.connect({
        hello: {
          type: "hello",
          protocol: 3,
          os: "linux",
          arch: "x64",
          home: "/home/worker",
          instance: Machine.Instance.make("worker"),
          processes: [],
        },
        send: () => {},
        messages: Stream.never,
      }),
      { startImmediately: true },
    )
    const link = Machine.PeerLink.make("link")
    const requests = [
      { type: "peer-accept", link, key: "key" },
      { type: "peer-connect", link, key: "key" },
      { type: "peer-allow", link, token: "token", port: 3000 },
      { type: "peer-forward", link, token: "token", port: 3000 },
      { type: "peer-close", link },
      { type: "peer-revoke", token: "token" },
      { type: "peer-receive", link, token: "token", path: "/file" },
      { type: "peer-send", link, token: "token", path: "/file" },
    ] satisfies ReadonlyArray<Machine.PeerRequest>
    const peers = yield* Effect.forEach(
      requests.filter((request) => USES_CONTROL_DEADLINE[request.type]),
      (request) => Effect.forkChild(machine.peer(request).pipe(Effect.flip), { startImmediately: true }),
    )
    const pending = yield* Effect.forEach(
      requests.filter((request) => !USES_CONTROL_DEADLINE[request.type]),
      (request) => Effect.forkChild(machine.peer(request), { startImmediately: true }),
    )
    yield* TestClock.adjust("60 seconds")
    for (const peer of peers) {
      expect(peer.pollUnsafe()).toBeDefined()
      const error = yield* Fiber.join(peer)
      expect(error).toBeInstanceOf(Machine.PeerTimeout)
      expect(error).toBeInstanceOf(Machine.Unknown)
      expect(error.message).toContain("peer request")
      expect(error.message).toContain("unknown")
    }
    for (const request of pending) expect(request.pollUnsafe()).toBeUndefined()
  }),
)

it.effect("does not hang when a peer close is part of failure cleanup", () =>
  Effect.gen(function* () {
    const machine = Machine.make(Environment.ID.make("gpu"))
    yield* Effect.forkChild(
      machine.connect({
        hello: {
          type: "hello",
          protocol: 3,
          os: "linux",
          arch: "x64",
          home: "/home/worker",
          instance: Machine.Instance.make("worker"),
          processes: [],
        },
        send: () => {},
        messages: Stream.never,
      }),
      { startImmediately: true },
    )
    const failed = yield* Effect.forkChild(
      Effect.fail("setup failed").pipe(
        Effect.onError(() =>
          machine.peer({ type: "peer-close", link: Machine.PeerLink.make("link") }).pipe(Effect.ignore),
        ),
        Effect.result,
      ),
      { startImmediately: true },
    )
    yield* TestClock.adjust("60 seconds")
    expect(failed.pollUnsafe()).toBeDefined()
  }),
)

it.effect("clears a timed-out peer request and ignores its late reply", () =>
  Effect.gen(function* () {
    const machine = Machine.make(Environment.ID.make("gpu"))
    const inbound = yield* Queue.unbounded<Exclude<Machine.FromWorker, Machine.Hello>>()
    const sent: Array<Machine.ToWorker> = []
    const busy: Array<boolean> = []
    yield* Effect.forkChild(
      machine.connect({
        hello: {
          type: "hello",
          protocol: 3,
          os: "linux",
          arch: "x64",
          home: "/home/worker",
          instance: Machine.Instance.make("worker"),
          processes: [],
        },
        send: (message) => sent.push(message),
        messages: Stream.fromQueue(inbound),
        busy: (value) => busy.push(value),
      }),
      { startImmediately: true },
    )
    const request: Machine.PeerRequest = {
      type: "peer-close",
      link: Machine.PeerLink.make("link"),
    }
    const first = yield* Effect.forkChild(machine.peer(request).pipe(Effect.flip), { startImmediately: true })
    yield* TestClock.adjust("60 seconds")
    expect(yield* Fiber.join(first)).toBeInstanceOf(Machine.Unknown)
    expect(busy).toEqual([false, true, false])
    const old = sent[0]
    if (old.type !== "peer-close") throw new Error("expected the first peer request")
    yield* Queue.offer(inbound, { type: "peer", req: old.req, ok: true })

    const second = yield* Effect.forkChild(machine.peer(request), { startImmediately: true })
    const next = sent[1]
    if (next.type !== "peer-close") throw new Error("expected the next peer request")
    yield* Queue.offer(inbound, { type: "peer", req: next.req, ok: true })
    yield* Fiber.join(second)
    expect(busy).toEqual([false, true, false, true, false])
  }),
)
