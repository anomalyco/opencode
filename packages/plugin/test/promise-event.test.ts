import { describe, expect, it } from "bun:test"
import { Deferred, Effect, Exit, PubSub, Schema, Scope, Stream } from "effect"
import { define } from "../src/effect/plugin.js"
import { fromPromise } from "../src/promise/adapter.js"
import type { Context, Plugin } from "../src/promise/plugin.js"

type EffectHost = Parameters<Parameters<typeof define>[0]["effect"]>[0]

function makeEventHost(pubsub: PubSub.PubSub<unknown>, onReady?: () => void): EffectHost {
  const unexpected = (): never => {
    throw new Error("Unexpected host call in promise-event test")
  }
  const stub: unknown = new Proxy(unexpected, {
    get: () => stub,
    apply: unexpected,
  })
  const fields: Record<PropertyKey, unknown> = {
    app: { name: "opencode", version: "test" },
    location: { directory: "/tmp/opencode-event-test", workspaceID: undefined },
    options: {},
    event: {
      subscribe: (input?: { readonly types?: ReadonlyArray<string> }) => {
        const types = input?.types?.length ? new Set<string>(input.types) : undefined
        return Stream.unwrap(
          PubSub.subscribe(pubsub).pipe(
            Effect.tap(() => Effect.sync(() => onReady?.())),
            Effect.map((subscription) =>
              Stream.fromSubscription(subscription).pipe(
                Stream.filter((event) => {
                  if (!types) return true
                  if (typeof event !== "object" || event === null || !("type" in event)) return false
                  return typeof event.type === "string" && types.has(event.type)
                }),
              ),
            ),
          ),
        )
      },
    },
  }
  return new Proxy(fields, {
    get(target, prop) {
      if (Object.hasOwn(target, prop)) return target[prop]
      return stub
    },
  }) as unknown as EffectHost
}

async function mount(id: string, pubsub: PubSub.PubSub<unknown>, scope: Scope.Closeable, onReady?: () => void) {
  let captured: Context | undefined
  const plugin: Plugin = {
    id,
    setup(context) {
      captured = context
    },
  }
  await Effect.runPromise(fromPromise(plugin).effect(makeEventHost(pubsub, onReady)).pipe(Scope.provide(scope)))
  if (!captured) throw new Error(`Plugin ${id} did not receive context`)
  return captured
}

async function openReady(
  pubsub: PubSub.PubSub<unknown>,
  id: string,
  scope: Scope.Closeable,
  options?: { readonly types?: ReadonlyArray<string>; readonly signal?: AbortSignal },
) {
  const ready = await Effect.runPromise(Deferred.make<void>())
  const plugin = await mount(id, pubsub, scope, () => {
    Deferred.doneUnsafe(ready, Exit.void)
  })
  const iterator = plugin.event.subscribe(options as never)[Symbol.asyncIterator]()
  const first = iterator.next()
  await Effect.runPromise(Deferred.await(ready))
  return { iterator, first }
}

function makeToolSuccessEvent(id: string, onRead?: () => void) {
  let callID = "call_1"
  const data: Record<string, unknown> = {
    sessionID: "ses_01J00000000000000000000001",
    assistantMessageID: "msg_01J00000000000000000000001",
    executed: true,
    content: [{ type: "text", text: "ok" }],
    metadata: { nested: { label: "initial" } },
  }
  if (onRead) {
    Object.defineProperty(data, "id", {
      enumerable: true,
      get() {
        onRead()
        return callID
      },
      set(value: string) {
        callID = value
      },
    })
  } else {
    data.id = callID
  }
  return {
    id,
    created: 1_700_000_000_000,
    type: "session.tool.success",
    durable: { aggregateID: "ses_01J00000000000000000000001", seq: 1, version: 2 },
    data,
  }
}

describe("Promise plugin shared event encoding", () => {
  it("encodes lazily and shares one frozen value across matching subscriptions and plugins", async () => {
    const scope = await Effect.runPromise(Scope.make())
    const pubsub = await Effect.runPromise(PubSub.unbounded<unknown>())
    try {
      // 0 matching subscribers: event is never encoded.
      let unmatchedReads = 0
      const unmatched = await openReady(pubsub, "unmatched", scope, { types: ["credential.switched"] })
      await Effect.runPromise(PubSub.publish(pubsub, makeToolSuccessEvent("evt_01", () => unmatchedReads++)))
      await unmatched.iterator.return?.()
      expect(await unmatched.first).toEqual({ done: true, value: undefined })
      expect(unmatchedReads).toBe(0)

      // 1 matching subscriber: baseline read count for a single encode.
      let singleReads = 0
      const single = await openReady(pubsub, "single", scope, { types: ["session.tool.success"] })
      await Effect.runPromise(PubSub.publish(pubsub, makeToolSuccessEvent("evt_02", () => singleReads++)))
      const singleResult = await single.first
      await single.iterator.return?.()
      expect(singleResult.done).toBe(false)
      expect(singleReads).toBeGreaterThan(0)

      // 3 concurrent matching subscribers across 3 plugins: exact same read count and shared frozen ref.
      let sharedReads = 0
      const sharedEvent = makeToolSuccessEvent("evt_03", () => sharedReads++)
      const sub1 = await openReady(pubsub, "sub-1", scope, { types: ["session.tool.success"] })
      const sub2 = await openReady(pubsub, "sub-2", scope)
      const sub3 = await openReady(pubsub, "sub-3", scope, { types: ["session.tool.success"] })
      await Effect.runPromise(PubSub.publish(pubsub, sharedEvent))
      const [r1, r2, r3] = await Promise.all([sub1.first, sub2.first, sub3.first])
      await Promise.all([sub1.iterator.return?.(), sub2.iterator.return?.(), sub3.iterator.return?.()])

      expect(sharedReads).toBe(singleReads)
      expect(r1.value).toBe(r2.value)
      expect(r2.value).toBe(r3.value)
      expect(Object.isFrozen(r1.value)).toBe(true)
      const encoded = r1.value as { data: { id: string; content: Array<unknown>; metadata: { nested: { label: string } } } }
      expect(Object.isFrozen(encoded.data)).toBe(true)
      expect(Object.isFrozen(encoded.data.content)).toBe(true)
      expect(Object.isFrozen(encoded.data.content[0])).toBe(true)
      expect(Object.isFrozen(encoded.data.metadata)).toBe(true)
      expect(Object.isFrozen(encoded.data.metadata.nested)).toBe(true)

      // Publisher raw object remains mutable and detached.
      expect(Object.isFrozen(sharedEvent)).toBe(false)
      expect(Object.isFrozen(sharedEvent.data)).toBe(false)
      expect(Object.isFrozen(sharedEvent.data.content)).toBe(false)
      expect(Object.isFrozen(sharedEvent.data.metadata)).toBe(false)
      sharedEvent.data.id = "mutated-raw"
      expect(encoded.data.id).toBe("call_1")
      expect(() => encoded.data.content.push({ type: "text", text: "extra" })).toThrow(TypeError)
      expect((r2.value as typeof encoded).data.content).toHaveLength(1)

      // Republished distinct object produces a distinct encoded object.
      const republished = await openReady(pubsub, "repub", scope, { types: ["session.tool.success"] })
      await Effect.runPromise(PubSub.publish(pubsub, makeToolSuccessEvent("evt_03")))
      const nextResult = await republished.first
      await republished.iterator.return?.()
      expect(nextResult.value).not.toBe(r1.value)
    } finally {
      await Effect.runPromise(Scope.close(scope, Exit.void))
    }
  })

  it("clones sparse arrays with own keys, symbols, cycles, null-proto, and own __proto__ safely", async () => {
    const scope = await Effect.runPromise(Scope.make())
    const pubsub = await Effect.runPromise(PubSub.unbounded<unknown>())
    try {
      const sym = Symbol("meta")
      const arrSym = Symbol("arr-meta")
      const sparse = new Array<unknown>(3)
      sparse[1] = "mid"
      Object.defineProperty(sparse, "tag", { value: 1, enumerable: true, writable: true, configurable: true })
      Object.defineProperty(sparse, arrSym, { value: 2, enumerable: true, writable: true, configurable: true })
      Object.defineProperty(sparse, "__proto__", {
        value: { polluted: true },
        enumerable: true,
        writable: true,
        configurable: true,
      })

      const cyclic: Record<string, unknown> = { name: "loop" }
      cyclic.self = cyclic
      const dict = Object.create(null) as Record<string, unknown>
      dict.ok = true
      const protoRecord = JSON.parse('{"__proto__":{"polluted":true}}') as Record<string, unknown>
      const hiddenSym = Symbol("hidden-meta")
      const withHidden: Record<PropertyKey, unknown> = {}
      Object.defineProperty(withHidden, "hidden", { value: { ok: true }, enumerable: false })
      Object.defineProperty(withHidden, hiddenSym, { value: { flag: 1 }, enumerable: false })
      const withSym: Record<PropertyKey, unknown> = { [sym]: { ok: true } }
      const rawRpc = {
        id: "evt_rpc_edge",
        created: 1_700_000_000_000,
        type: "rpc.demo.edge",
        location: { directory: "/tmp/opencode-event-test" },
        data: { sparse, cyclic, dict, protoRecord, withHidden, withSym },
      }

      const edge = await openReady(pubsub, "edge", scope, { types: ["rpc.demo.edge"] })
      await Effect.runPromise(PubSub.publish(pubsub, rawRpc))
      const edgeRes = await edge.first
      await edge.iterator.return?.()

      const data = (edgeRes.value as { data: Record<string, unknown> }).data
      const outSparse = data.sparse as Array<unknown> & Record<PropertyKey, unknown>
      const outCyclic = data.cyclic as Record<string, unknown>
      const outProto = data.protoRecord as Record<string, unknown>
      const outWithHidden = data.withHidden as Record<PropertyKey, unknown>
      const outWithSym = data.withSym as Record<PropertyKey, unknown>

      expect(Object.getOwnPropertyDescriptor(outWithHidden, "hidden")).toMatchObject({
        value: { ok: true },
        enumerable: false,
      })
      expect(Object.isFrozen(outWithHidden.hidden)).toBe(true)
      expect(Object.isFrozen(withHidden.hidden)).toBe(false)
      expect(Object.getOwnPropertyDescriptor(outWithHidden, hiddenSym)).toMatchObject({
        value: { flag: 1 },
        enumerable: false,
      })
      expect(Object.isFrozen(outWithHidden[hiddenSym])).toBe(true)
      expect(Object.isFrozen(withHidden[hiddenSym])).toBe(false)

      expect(outSparse.length).toBe(3)
      expect(Object.hasOwn(outSparse, 0)).toBe(false)
      expect(outSparse[1]).toBe("mid")
      expect(Object.hasOwn(outSparse, 2)).toBe(false)
      expect(outSparse.tag).toBe(1)
      expect(outSparse[arrSym]).toBe(2)
      expect(Object.hasOwn(outSparse, "__proto__")).toBe(true)
      expect(Object.getPrototypeOf(outSparse)).toBe(Array.prototype)
      expect(Object.isFrozen(outSparse)).toBe(true)
      expect(Object.isFrozen(sparse)).toBe(false)
      expect(outCyclic.self).toBe(outCyclic)
      expect(Object.isFrozen(outCyclic)).toBe(true)
      expect(Object.isFrozen(cyclic)).toBe(false)
      expect(Object.getPrototypeOf(data.dict)).toBeNull()
      expect(Object.isFrozen(data.dict)).toBe(true)
      expect(Object.hasOwn(outProto, "__proto__")).toBe(true)
      expect(Object.getPrototypeOf(outProto)).toBe(Object.prototype)
      expect(Object.isFrozen(outProto)).toBe(true)
      expect(outWithSym[sym]).toEqual({ ok: true })
      expect(Object.isFrozen(outWithSym[sym])).toBe(true)
    } finally {
      await Effect.runPromise(Scope.close(scope, Exit.void))
    }
  })

  it("falls back to per-subscriber encoding for non-plain values, subclasses, and RegExp object lastIndex", async () => {
    const scope = await Effect.runPromise(Scope.make())
    const pubsub = await Effect.runPromise(PubSub.unbounded<unknown>())
    try {
      class CustomDate extends Date {}
      class CustomArray extends Array<number> {}
      class Box {
        constructor(public tag: string) {}
      }
      const pattern = /abc/gi
      pattern.lastIndex = { i: 1 } as unknown as number
      const buf = new ArrayBuffer(8)
      const u = new Uint8Array(buf)
      const v = new DataView(buf)
      const rawRpc = {
        id: "evt_rpc_nonplain",
        created: 1_700_000_000_000,
        type: "rpc.demo.nonplain",
        location: { directory: "/tmp/opencode-event-test" },
        data: {
          customDate: new CustomDate(1_700_000_000_000),
          customArray: new CustomArray(1, 2),
          box: new Box("initial"),
          pattern,
          buf,
          u,
          v,
          map: new Map([["k", 1]]),
          set: new Set(["a"]),
        },
      }

      const subA = await openReady(pubsub, "np-a", scope, { types: ["rpc.demo.nonplain"] })
      const subB = await openReady(pubsub, "np-b", scope, { types: ["rpc.demo.nonplain"] })
      await Effect.runPromise(PubSub.publish(pubsub, rawRpc))
      const [resA, resB] = await Promise.all([subA.first, subB.first])
      await Promise.all([subA.iterator.return?.(), subB.iterator.return?.()])

      type NonPlainPayload = {
        data: {
          customDate: CustomDate
          customArray: CustomArray
          box: Box
          pattern: RegExp
          buf: ArrayBuffer
          u: Uint8Array
          v: DataView
          map: Map<string, number>
          set: Set<string>
        }
      }
      const a = resA.value as NonPlainPayload
      const b = resB.value as NonPlainPayload
      expect(a).not.toBe(b)
      expect(a.data.customDate).toBeInstanceOf(CustomDate)
      expect(b.data.customDate).toBeInstanceOf(CustomDate)
      expect(a.data.customArray).toBeInstanceOf(CustomArray)
      expect(b.data.customArray).toBeInstanceOf(CustomArray)
      expect(a.data.box).toBeInstanceOf(Box)
      expect(b.data.box).toBeInstanceOf(Box)
      expect(a.data.u.buffer).toBe(a.data.buf)
      expect(a.data.v.buffer).toBe(a.data.buf)
      expect(Object.isFrozen(a.data.map)).toBe(false)
      expect(Object.isFrozen(a.data.set)).toBe(false)
      expect(Object.isFrozen(a.data.pattern.lastIndex)).toBe(false)

      // Nested throwing and side-effecting getters inside Schema.Unknown are never invoked during snapshot prep.
      let getterCalls = 0
      const throwingNested = {
        get bad() {
          getterCalls++
          throw new Error("nested getter")
        },
      }
      const getterEvent = {
        id: "evt_rpc_getter",
        created: 1_700_000_000_000,
        type: "rpc.demo.getter",
        location: { directory: "/tmp/opencode-event-test" },
        data: { nested: throwingNested },
      }
      const gA = await openReady(pubsub, "g-a", scope, { types: ["rpc.demo.getter"] })
      const gB = await openReady(pubsub, "g-b", scope, { types: ["rpc.demo.getter"] })
      await Effect.runPromise(PubSub.publish(pubsub, getterEvent))
      const [grA, grB] = await Promise.all([gA.first, gB.first])
      await Promise.all([gA.iterator.return?.(), gB.iterator.return?.()])
      expect(grA.done).toBe(false)
      expect(grB.done).toBe(false)
      expect(grA.value).not.toBe(grB.value)
      expect(getterCalls).toBe(0)

      const created: Array<object> = []
      const changingNested = {
        get changing() {
          const obj = { seq: created.length }
          created.push(obj)
          return obj
        },
      }
      const changingEvent = {
        id: "evt_rpc_changing",
        created: 1_700_000_000_000,
        type: "rpc.demo.changing",
        location: { directory: "/tmp/opencode-event-test" },
        data: { nested: changingNested },
      }
      const cA = await openReady(pubsub, "c-a", scope, { types: ["rpc.demo.changing"] })
      const cB = await openReady(pubsub, "c-b", scope, { types: ["rpc.demo.changing"] })
      await Effect.runPromise(PubSub.publish(pubsub, changingEvent))
      const [crA, crB] = await Promise.all([cA.first, cB.first])
      await Promise.all([cA.iterator.return?.(), cB.iterator.return?.()])
      expect(crA.done).toBe(false)
      expect(crB.done).toBe(false)
      expect(crA.value).not.toBe(crB.value)
      expect(created.length).toBe(0)
      const val = (crA.value as { data: { nested: { changing: object } } }).data.nested.changing
      expect(Object.isFrozen(val)).toBe(false)

      // Non-enumerable getter and non-enumerable Date also trigger uncacheable fallback without invoking getters.
      let hiddenGetterCalls = 0
      const hiddenGetter = {}
      Object.defineProperty(hiddenGetter, "hidden", {
        enumerable: false,
        get() {
          hiddenGetterCalls++
          return 123
        },
      })
      const hgA = await openReady(pubsub, "hg-a", scope, { types: ["rpc.demo.hgetter"] })
      const hgB = await openReady(pubsub, "hg-b", scope, { types: ["rpc.demo.hgetter"] })
      await Effect.runPromise(
        PubSub.publish(pubsub, {
          id: "evt_rpc_hgetter",
          created: 1_700_000_000_000,
          type: "rpc.demo.hgetter",
          location: { directory: "/tmp/opencode-event-test" },
          data: { nested: hiddenGetter },
        }),
      )
      const [hgrA, hgrB] = await Promise.all([hgA.first, hgB.first])
      await Promise.all([hgA.iterator.return?.(), hgB.iterator.return?.()])
      expect(hgrA.value).not.toBe(hgrB.value)
      expect(hiddenGetterCalls).toBe(0)

      const hiddenDate = {}
      Object.defineProperty(hiddenDate, "hidden", {
        enumerable: false,
        value: new Date(0),
      })
      const hdA = await openReady(pubsub, "hd-a", scope, { types: ["rpc.demo.hdate"] })
      const hdB = await openReady(pubsub, "hd-b", scope, { types: ["rpc.demo.hdate"] })
      await Effect.runPromise(
        PubSub.publish(pubsub, {
          id: "evt_rpc_hdate",
          created: 1_700_000_000_000,
          type: "rpc.demo.hdate",
          location: { directory: "/tmp/opencode-event-test" },
          data: { nested: hiddenDate },
        }),
      )
      const [hdrA, hdrB] = await Promise.all([hdA.first, hdB.first])
      await Promise.all([hdA.iterator.return?.(), hdB.iterator.return?.()])
      expect(hdrA.value).not.toBe(hdrB.value)
      expect((hdrA.value as { data: { nested: { hidden: Date } } }).data.nested.hidden).toBeInstanceOf(Date)

      // Deep plain graphs (30,000 nested objects) clone and freeze iteratively without overflowing the stack.
      let deep: Record<string, unknown> = { leaf: 1 }
      for (let i = 0; i < 30_000; i++) deep = { child: deep }
      const dA = await openReady(pubsub, "deep-a", scope, { types: ["rpc.demo.deep"] })
      const dB = await openReady(pubsub, "deep-b", scope, { types: ["rpc.demo.deep"] })
      await Effect.runPromise(
        PubSub.publish(pubsub, {
          id: "evt_rpc_deep",
          created: 1_700_000_000_000,
          type: "rpc.demo.deep",
          location: { directory: "/tmp/opencode-event-test" },
          data: { deep },
        }),
      )
      const [drA, drB] = await Promise.all([dA.first, dB.first])
      await Promise.all([dA.iterator.return?.(), dB.iterator.return?.()])
      expect(drA.value).toBe(drB.value)
      expect(Object.isFrozen((drA.value as { data: { deep: object } }).data.deep)).toBe(true)
      expect(Object.isFrozen(deep)).toBe(false)

      // Proxy-wrapped arrays and plain objects route to uncacheable without invoking traps during preparation.
      let arrayTrapCalls = 0
      const proxyArray = new Proxy([1], {
        get(target, key) {
          if (key === "length") arrayTrapCalls++
          if (key === "0") return 99
          return target[key as keyof typeof target]
        },
      })
      const paA = await openReady(pubsub, "pa-a", scope, { types: ["rpc.demo.proxy-array"] })
      const paB = await openReady(pubsub, "pa-b", scope, { types: ["rpc.demo.proxy-array"] })
      await Effect.runPromise(
        PubSub.publish(pubsub, {
          id: "evt_rpc_proxy_array",
          created: 1_700_000_000_000,
          type: "rpc.demo.proxy-array",
          location: { directory: "/tmp/opencode-event-test" },
          data: { p: proxyArray },
        }),
      )
      const [parA, parB] = await Promise.all([paA.first, paB.first])
      await Promise.all([paA.iterator.return?.(), paB.iterator.return?.()])
      expect(arrayTrapCalls).toBe(0)
      expect(parA.value).not.toBe(parB.value)
      expect((parA.value as { data: { p: Array<number> } }).data.p[0]).toBe(99)
      expect((parB.value as { data: { p: Array<number> } }).data.p[0]).toBe(99)

      let objectTrapCalls = 0
      const proxyObj = new Proxy({ x: 1 }, {
        get(target, key) {
          if (key === "x") return 42
          objectTrapCalls++
          return target[key as keyof typeof target]
        },
      })
      const poA = await openReady(pubsub, "po-a", scope, { types: ["rpc.demo.proxy-obj"] })
      const poB = await openReady(pubsub, "po-b", scope, { types: ["rpc.demo.proxy-obj"] })
      await Effect.runPromise(
        PubSub.publish(pubsub, {
          id: "evt_rpc_proxy_obj",
          created: 1_700_000_000_000,
          type: "rpc.demo.proxy-obj",
          location: { directory: "/tmp/opencode-event-test" },
          data: { obj: proxyObj },
        }),
      )
      const [porA, porB] = await Promise.all([poA.first, poB.first])
      await Promise.all([poA.iterator.return?.(), poB.iterator.return?.()])
      expect(objectTrapCalls).toBe(0)
      expect(porA.value).not.toBe(porB.value)
      expect((porA.value as { data: { obj: { x: number } } }).data.obj.x).toBe(42)
      expect((porB.value as { data: { obj: { x: number } } }).data.obj.x).toBe(42)

      // Prototype-stripped Date with null prototype retains its internal slot via uncacheable fallback.
      const nullProtoDate = Object.setPrototypeOf(new Date(123), null)
      const npdA = await openReady(pubsub, "npd-a", scope, { types: ["rpc.demo.npd"] })
      const npdB = await openReady(pubsub, "npd-b", scope, { types: ["rpc.demo.npd"] })
      await Effect.runPromise(
        PubSub.publish(pubsub, {
          id: "evt_rpc_npd",
          created: 1_700_000_000_000,
          type: "rpc.demo.npd",
          location: { directory: "/tmp/opencode-event-test" },
          data: { p: nullProtoDate },
        }),
      )
      const [npdrA, npdrB] = await Promise.all([npdA.first, npdB.first])
      await Promise.all([npdA.iterator.return?.(), npdB.iterator.return?.()])
      expect(npdrA.value).not.toBe(npdrB.value)
      expect((npdrA.value as { data: { p: unknown } }).data.p).toBe(nullProtoDate)
      expect(Date.prototype.getTime.call((npdrA.value as { data: { p: unknown } }).data.p)).toBe(123)
    } finally {
      await Effect.runPromise(Scope.close(scope, Exit.void))
    }
  })

  it("settles cleanly on synchronous throws, schema errors, and aborted subscribers", async () => {
    const scope = await Effect.runPromise(Scope.make())
    const pubsub = await Effect.runPromise(PubSub.unbounded<unknown>())
    try {
      // Synchronous throw during encode(event) must not leave a permanently pending Deferred.
      const boom = new Error("sync getter boom")
      const throwingEvent = {
        id: "evt_boom",
        get type() {
          throw boom
        },
      }
      const throw1 = await openReady(pubsub, "throw-1", scope)
      const throw2 = await openReady(pubsub, "throw-2", scope)
      await Effect.runPromise(PubSub.publish(pubsub, throwingEvent))
      const [tErr1, tErr2] = await Promise.all([throw1.first.catch((err) => err), throw2.first.catch((err) => err)])
      await Promise.all([throw1.iterator.return?.(), throw2.iterator.return?.()])
      expect(tErr1).toBe(boom)
      expect(tErr2).toBe(boom)

      // Schema errors propagate to concurrent subscribers without deadlocking.
      const bad1 = await openReady(pubsub, "bad-1", scope, { types: ["session.tool.success"] })
      const bad2 = await openReady(pubsub, "bad-2", scope, { types: ["session.tool.success"] })
      await Effect.runPromise(PubSub.publish(pubsub, { id: "bad", type: "session.tool.success", data: {} }))
      const [sErr1, sErr2] = await Promise.all([bad1.first.catch((err) => err), bad2.first.catch((err) => err)])
      await Promise.all([bad1.iterator.return?.(), bad2.iterator.return?.()])
      expect(sErr1).toBeInstanceOf(Schema.SchemaError)
      expect(sErr2).toBeInstanceOf(Schema.SchemaError)

      // Aborting one subscriber does not disrupt another subscriber receiving subsequent events.
      const controller = new AbortController()
      const aborted = await openReady(pubsub, "aborted", scope, {
        types: ["session.tool.success"],
        signal: controller.signal,
      })
      const healthy = await openReady(pubsub, "healthy", scope, { types: ["session.tool.success"] })
      controller.abort()
      expect(await aborted.first).toEqual({ done: true, value: undefined })
      await Effect.runPromise(PubSub.publish(pubsub, makeToolSuccessEvent("evt_healthy")))
      const healthyResult = await healthy.first
      await healthy.iterator.return?.()
      expect(healthyResult.done).toBe(false)
      expect((healthyResult.value as { data: { id: string } }).data.id).toBe("call_1")
    } finally {
      await Effect.runPromise(Scope.close(scope, Exit.void))
    }
  })
})
