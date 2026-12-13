import { describe, expect, test } from "bun:test"
import { Context, Deferred, Effect, Fiber, Option, Schema, Scope } from "effect"
import { CodeMode, Extension, Host, Tool } from "../src/index.js"

const held: Array<unknown> = []
const config = { retries: 3, nested: { deep: true } }
const requests: Array<unknown> = []
const extension = Extension.make({
  name: "web",
  globals: {
    keep: (value: unknown) => {
      held.push(value)
      return value
    },
    settings: () => config,
    later: async (value: number) => value + 1,
    first: (map: Map<unknown, unknown>) => map.get("k"),
    fetch: async (url: string, init?: { method?: string }) => {
      requests.push([url, init])
      const bytes = new TextEncoder().encode(`{"url":"${url}"}`)
      return {
        status: 200,
        ok: true,
        headers: { get: (name: string) => (name === "content-type" ? "application/json" : null) },
        text: () => new TextDecoder().decode(bytes),
        json: () => JSON.parse(new TextDecoder().decode(bytes)),
        bytes: () => bytes,
        handlers: [(step: number) => step + 1],
      }
    },
  },
})

const runtime = CodeMode.make({ tools: {}, extensions: [extension] })

const value = async (code: string, target = runtime) => {
  const result = await Effect.runPromise(target.execute(code))
  if (!result.ok) throw new Error(`expected success, got ${result.error.kind}: ${result.error.message}`)
  return result.value
}

const failure = async (code: string, target = runtime) => {
  const result = await Effect.runPromise(target.execute(code))
  if (result.ok) throw new Error(`expected failure, got value ${JSON.stringify(result.value)}`)
  return result.error
}

describe("extension functions", () => {
  test("a global is callable, awaitable, and not constructible", async () => {
    expect(await value(`return await later(1)`)).toBe(2)
    expect(await value(`return [typeof later, later.name, later.length]`)).toEqual(["function", "later", 1])
    expect((await failure(`new later()`)).message).toContain("new later(...) is not supported")
  })

  test("a function inside a result is callable and crosses the same way", async () => {
    requests.length = 0
    expect(
      await value(
        `const res = await fetch("https://a.test/", { method: "GET" }); return [res.status, res.ok, res.headers.get("content-type"), res.text(), res.json(), [...res.bytes()].length, typeof res.json, res.json.name, res.handlers[0](1)]`,
      ),
    ).toEqual([
      200,
      true,
      "application/json",
      '{"url":"https://a.test/"}',
      { url: "https://a.test/" },
      25,
      "function",
      "json",
      2,
    ])
    expect(requests).toEqual([["https://a.test/", { method: "GET" }]])
  })

  test("a function inside a result is named by its path in diagnostics", async () => {
    expect(
      (await failure(`const res = await fetch("https://a.test/"); res.handlers[0]([1].keys())`)).message,
    ).toContain("Argument 1 to fetch.handlers[0] contains an iterator")
    const target = CodeMode.make({
      extensions: [Extension.make({ name: "odd", globals: { make: () => ({ sym: () => Symbol("s") }) } })],
    })
    expect((await failure(`make().sym()`, target)).message).toContain("make.sym produced a symbol")
  })

  test("a function is invisible to the data boundary like any program function", async () => {
    expect(await value(`return await fetch("https://a.test/")`)).toEqual({
      status: 200,
      ok: true,
      headers: {},
      handlers: [null],
    })
    expect(await value(`return JSON.stringify((await fetch("https://a.test/")).headers)`)).toBe("{}")
  })

  test("a host function passed back arrives as itself, wherever it sits", async () => {
    const files = new WeakMap<Function, string>()
    const target = CodeMode.make({
      extensions: [
        Extension.make({
          name: "files",
          globals: {
            file: (name: string) => {
              const text = async () => `text of ${name}`
              files.set(text, name)
              return { name, text }
            },
            copy: Host.fn(
              (args) => {
                const [dest, source] = args as [string, { text: () => Promise<string> }]
                return Promise.all([dest, files.get(source.text), source.text()])
              },
              { type: "async", takesFunctions: true },
            ),
          },
        }),
      ],
    })
    expect(await value(`return await copy("b", file("a"))`, target)).toEqual(["b", "a", "text of a"])
    expect(await value(`const f = file("a"); return await copy("b", { text: f.text })`, target)).toEqual([
      "b",
      "a",
      "text of a",
    ])
  })

  test("a program function or a global passed to the host is left out, like any function", async () => {
    const taken: Array<unknown> = []
    const target = CodeMode.make({
      extensions: [
        Extension.make({
          name: "gated",
          globals: { fs: { rm: () => undefined }, take: (value: unknown) => void taken.push(value) },
        }),
      ],
    })
    await value(
      `take({ text: async () => "x" }); take({ text: take }); take(fs.rm); take({ a: fs.rm }); take(fs)`,
      target,
    )
    expect(taken).toEqual([{}, {}, undefined, {}, {}])
  })

  test("a constructible global works with new and returns what the host function returns", async () => {
    const target = CodeMode.make({
      extensions: [
        Extension.make({
          name: "glob",
          globals: {
            Glob: Host.fn((args) => ({ match: (name: string) => name.endsWith(args[0] as string) }), {
              constructible: true,
            }),
          },
        }),
      ],
    })
    expect(await value(`const g = new Glob(".ts"); return [g.match("a.ts"), g.match("a.js")]`, target)).toEqual([
      true,
      false,
    ])
    expect(await value(`return Glob(".ts").match("a.ts")`, target)).toBe(true)
    expect(await value(`return new Glob(...[".ts"]).match("a.ts")`, target)).toBe(true)
    expect((await failure(`new (new Glob(".ts").match)("a")`, target)).message).toContain("is not supported")
  })

  test("a constructible global that blocks on the host gives new its value", async () => {
    const target = CodeMode.make({
      extensions: [
        Extension.make({
          name: "sum",
          globals: {
            Sum: Host.fn(
              (args) => Effect.succeed({ total: args.reduce<number>((total, value) => total + (value as number), 0) }),
              { constructible: true },
            ),
          },
        }),
      ],
    })
    expect(await value(`return new Sum(1, 2).total + 1`, target)).toBe(4)
    expect(await value(`return new Sum(...[1, 2]).total + 1`, target)).toBe(4)
    // An argument that is still a promise is awaited first, as in a plain call.
    expect(await value(`return new Sum((async () => { await null; return 1 })(), 2).total + 1`, target)).toBe(4)
  })

  test("a Host.namespace resolves host functions through the extension hooks", async () => {
    const calls: Array<string> = []
    const target = CodeMode.make({
      extensions: [
        Extension.make({
          name: "lazy",
          globals: {
            ns: Host.namespace({
              keys: () => ["read", "nested"],
              resolve: (path) => {
                const found = path.join(".")
                if (found === "read") return Host.fn((args) => `read ${args[0]}`)
                if (found === "nested.work") return Host.fn(() => 1)
                return Host.missing(`no ${found}`)
              },
            }),
          },
        }),
      ],
      hooks: {
        "extension.before": (call) => Effect.sync(() => void calls.push(call.name)),
        "extension.after": (call, result) => Effect.sync(() => void calls.push(`${call.name} ${result.status}`)),
      },
    })
    expect(await value(`return [await ns.read("a"), ns.nested.work(), Object.keys(ns)]`, target)).toEqual([
      "read a",
      1,
      ["read", "nested"],
    ])
    expect(calls).toEqual(["ns.read", "ns.read success", "ns.nested.work", "ns.nested.work success"])
    expect((await failure(`ns.missing()`, target)).message).toContain("no missing")
  })

  test("a class global is only a function; calling it throws the host TypeError", async () => {
    const target = CodeMode.make({ extensions: [Extension.make({ name: "cls", globals: { Bag: class Bag {} } })] })
    expect((await failure(`Bag()`, target)).message).toContain("without")
    expect((await failure(`new Bag()`, target)).message).toContain("new Bag(...) is not supported")
  })

  test("Host.fn and Host.durableFn with properties are callable, expose members, and fire hooks with dotted names", async () => {
    const events: Array<string> = []
    const plainWithProps = Object.assign((value: string) => `plain:${value}`, {
      helper: (value: string) => `helper:${value}`,
    })
    const target = CodeMode.make({
      extensions: [
        Extension.make({
          name: "agents",
          globals: {
            fnWithProps: Host.fn((args) => `call:${args[0]}`, {
              type: "async",
              properties: {
                version: 2,
                nested: { ping: Host.fn(() => "pong") },
              },
            }),
            agent: Host.durableFn({
              start: (args) => Effect.succeed({ prompt: String(args[0]) }),
              wait: (data) => Effect.succeed(`ran:${data.prompt}`),
              cancel: () => Effect.void,
              properties: {
                start: Host.fn((args) => Effect.succeed(`started:${args[0]}`), { type: "async" }),
              },
            }),
            plain: plainWithProps,
          },
        }),
      ],
      hooks: {
        "extension.before": (call) => Effect.sync(() => void events.push(`before:${call.extension}:${call.name}`)),
        "extension.after": (call, result) =>
          Effect.sync(() => void events.push(`after:${call.extension}:${call.name}:${result.status}`)),
      },
    })
    expect(
      await value(
        `return [
          typeof fnWithProps,
          await fnWithProps("a"),
          fnWithProps.version,
          fnWithProps.nested.ping(),
          typeof agent,
          await agent("task"),
          await agent.start("worker"),
          plain("x"),
          plain.helper("y"),
        ]`,
        target,
      ),
    ).toEqual(["function", "call:a", 2, "pong", "function", "ran:task", "started:worker", "plain:x", "helper:y"])
    expect(events).toEqual([
      "before:agents:fnWithProps",
      "after:agents:fnWithProps:success",
      "before:agents:fnWithProps.nested.ping",
      "after:agents:fnWithProps.nested.ping:success",
      "before:agents:agent",
      "after:agents:agent:success",
      "before:agents:agent.start",
      "after:agents:agent.start:success",
      "before:agents:plain",
      "after:agents:plain:success",
      "before:agents:plain.helper",
      "after:agents:plain.helper:success",
    ])
  })

  test("a Host.durableFn with properties suspends and resumes cleanly", async () => {
    const events: Array<string> = []
    let starts = 0
    let waits = 0
    let firstWaiting = Deferred.makeUnsafe<void>()
    let releaseWait = Deferred.makeUnsafe<string>()
    const ext = Extension.make({
      name: "agents",
      globals: {
        agent: Host.durableFn({
          start: (args) =>
            Effect.sync(() => {
              starts++
              return { prompt: String(args[0]) }
            }),
          wait: (data) =>
            Effect.gen(function* () {
              waits++
              yield* Deferred.succeed(firstWaiting, undefined)
              const answer = yield* Deferred.await(releaseWait)
              return `${data.prompt}:${answer}`
            }),
          cancel: () => Effect.void,
          properties: {
            start: Host.fn((args) => Effect.succeed(`handle:${args[0]}`), { type: "async" }),
          },
        }),
      },
    })
    const hooks: CodeMode.Hooks = {
      "extension.before": (call) => Effect.sync(() => void events.push(`before:${call.name}`)),
      "extension.after": (call, result) => Effect.sync(() => void events.push(`after:${call.name}:${result.status}`)),
    }
    const target = CodeMode.make({ extensions: [ext], hooks })
    const program = target.program(
      `const first = await agent("work"); const second = await agent.start("after"); return [first, second]`,
      undefined,
      { runId: "durable-props" },
    )
    const fiber = Effect.runFork(program.run())
    await Effect.runPromise(Deferred.await(firstWaiting))
    const suspended = await Effect.runPromise(program.suspend())
    expect(suspended.ok).toBe("suspended")
    if (suspended.ok !== "suspended") throw new Error("expected suspend")
    expect(await Effect.runPromise(Fiber.join(fiber))).toBe(suspended)
    expect(starts).toBe(1)
    expect(waits).toBe(1)
    expect(events).toEqual(["before:agent"])

    firstWaiting = Deferred.makeUnsafe<void>()
    releaseWait = Deferred.makeUnsafe<string>()
    const resumed = CodeMode.make({ extensions: [ext], hooks }).resume(CodeMode.toBytes(suspended.state))
    const resumedFiber = Effect.runFork(resumed.run())
    await Effect.runPromise(Deferred.await(firstWaiting))
    await Effect.runPromise(Deferred.succeed(releaseWait, "done"))
    expect(await Effect.runPromise(Fiber.join(resumedFiber))).toMatchObject({
      ok: true,
      value: ["work:done", "handle:after"],
    })
    expect(starts).toBe(1)
    expect(waits).toBe(2)
    expect(events).toEqual(["before:agent", "after:agent:success", "before:agent.start", "after:agent.start:success"])
  })
  test("host function members cross the same with or without extension hooks", async () => {
    const made = () => 1
    const make = () =>
      Extension.make({
        name: "members",
        globals: {
          tool: Host.fn(() => 1, {
            properties: {
              later: async (value: number) => value + 1,
              now: (value: number) => value + 1,
              make: () => made,
              same: (fn: unknown) => fn === made,
            },
          }),
          job: Host.durableFn({
            start: () => Effect.succeed({}),
            wait: () => Effect.succeed({ value: 1 }),
            cancel: () => Effect.void,
            properties: { given: (fn: unknown) => typeof fn },
          }),
          ns: Host.namespace({
            keys: () => ["read"],
            resolve: (path) =>
              path.join(".") === "read"
                ? Host.fn(() => 1, { properties: { given: (fn: unknown) => typeof fn } })
                : Host.missing(`no ${path.join(".")}`),
          }),
        },
      })
    const code = `const p = tool.later(1); const f = tool.make(); return [p instanceof Promise, await p, tool.now(1) instanceof Promise, tool.same(f), job.given(() => 1), typeof ns.read()]`
    const plain = await value(code, CodeMode.make({ extensions: [make()] }))
    const hooked = await value(
      code,
      CodeMode.make({ extensions: [make()], hooks: { "extension.before": () => Effect.void } }),
    )
    expect(plain).toEqual(hooked)
    expect(plain).toEqual([true, 2, false, false, "undefined", "number"])
  })
})

describe("values are converted at the boundary, never shared", () => {
  test("plain data passed in is a copy the program cannot change afterwards", async () => {
    held.length = 0
    await value(
      `const o = { n: 1, list: [1], d: new Date(0), u: new URL("https://a.test/") }; keep(o); o.n = 2; o.list.push(2)`,
    )
    expect(held[0]).toEqual({ n: 1, list: [1], d: new Date(0), u: new URL("https://a.test/") })
  })

  test("plain data returned is a copy; program writes never reach the host", async () => {
    expect(await value(`const s = settings(); s.retries = 0; s.nested.deep = false; return s`)).toEqual({
      retries: 0,
      nested: { deep: false },
    })
    expect(config).toEqual({ retries: 3, nested: { deep: true } })
  })

  test("the same host value returned twice is two program values", async () => {
    expect(await value(`return settings() === settings()`)).toBe(false)
    expect(await value(`return keep(settings()) === settings()`)).toBe(false)
  })

  test("Map and Set contents are converted element-wise", async () => {
    expect(await value(`return first(new Map([["k", { z: 1 }]]))`)).toEqual({ z: 1 })
    held.length = 0
    await value(`const inner = { z: 1 }; keep(new Set([inner])); inner.z = 2`)
    expect([...(held[0] as Set<{ z: number }>)][0]).toEqual({ z: 1 })
  })

  test("Headers cross as copies in both directions", async () => {
    const stored = new Headers({ "X-A": "1" })
    const target = CodeMode.make({
      extensions: [
        Extension.make({
          name: "http",
          globals: {
            headers: () => stored,
            keep: (value: Headers) => {
              held.push(value)
              return value
            },
          },
        }),
      ],
    })
    held.length = 0
    expect(
      await value(
        `const h = headers(); h.set("x-a", "2"); const back = keep(h); back.set("x-a", "3"); return [h instanceof Headers, h.get("x-a"), back === h, back.get("x-a"), [...back]]`,
        target,
      ),
    ).toEqual([true, "2", false, "3", [["x-a", "3"]]])
    expect(stored.get("x-a")).toBe("1")
    expect(held[0]).toBeInstanceOf(Headers)
    expect((held[0] as Headers).get("x-a")).toBe("2")
  })

  test("typed arrays cross as copies in both directions; ArrayBuffer comes in as Uint8Array", async () => {
    const stored = new Uint8Array([1, 2, 3])
    const wide = new Uint16Array([7, 8])
    const target = CodeMode.make({
      extensions: [
        Extension.make({
          name: "bin",
          globals: {
            stored: () => stored,
            buffer: () => stored.buffer,
            wide: () => wide,
            first: (bytes: Uint8Array | Uint16Array) => {
              bytes[0] = 99
              return bytes.constructor.name
            },
          },
        }),
      ],
    })
    expect(
      await value(
        `const b = stored(); b[0] = 42; const w = wide(); w[0] = 12; const mine = new Uint8Array([5]); const name = first(mine); const wname = first(w); return [[...b], [...stored()], [...buffer()], b instanceof Uint8Array, name, mine[0], [...w], [...wide()], w instanceof Uint16Array, wname]`,
        target,
      ),
    ).toEqual([[42, 2, 3], [1, 2, 3], [1, 2, 3], true, "Uint8Array", 5, [12, 8], [7, 8], true, "Uint16Array"])
    expect([...stored]).toEqual([1, 2, 3])
    expect([...wide]).toEqual([7, 8])
    expect((await failure(`wide()`, target)).message).toContain("A Uint16Array cannot cross to the host as data")
  })

  test("extensions can opt into ArrayBuffers in both directions", async () => {
    const target = CodeMode.make({ arrayBuffers: "preserve", extensions: [extension] })
    held.length = 0
    expect(
      await value(
        `const buf = keep(new Uint8Array([1, 2]).buffer)
         new DataView(buf).setUint8(0, 9)
         return [buf instanceof ArrayBuffer, ...new Uint8Array(buf)]`,
        target,
      ),
    ).toEqual([true, 9, 2])
    expect(held[0]).toBeInstanceOf(ArrayBuffer)
    expect(held[0]).toEqual(new Uint8Array([1, 2]).buffer)
  })

  test("a __proto__ key never reaches the host object", async () => {
    held.length = 0
    await value(`keep({ __proto__: { polluted: true }, a: 1 })`)
    expect(Object.assign({}, held[0] as object)).not.toHaveProperty("polluted")
    expect(held[0]).toEqual({ a: 1 })
  })

  test("a program Error crosses as a host Error with its name, message, cause, and own data", async () => {
    held.length = 0
    await value(`keep(new TypeError("bad"))`)
    expect(held[0]).toBeInstanceOf(TypeError)
    expect((held[0] as Error).message).toBe("bad")
    expect(Object.keys(held[0] as object)).toEqual([])
    held.length = 0
    await value(`
      const e = new Error("m", { cause: new RangeError("root") })
      e.code = "ENOENT"; e.detail = { path: "x" }
      e.stack = "chosen"; e.toString = 1; e.constructor = 2; e.fn = () => 1
      keep(e)`)
    const crossed = held[0] as Error & Record<string, unknown>
    expect(crossed.cause).toBeInstanceOf(RangeError)
    expect((crossed.cause as Error).message).toBe("root")
    expect(Object.keys(crossed)).toEqual(["code", "detail"])
    expect(crossed.detail).toEqual({ path: "x" })
    expect(crossed.stack).not.toBe("chosen")
    expect(String(crossed)).toBe("Error: m")
    expect(crossed.constructor).toBe(Error)
  })

  test("an Error with an unknown name crosses as a plain Error", async () => {
    held.length = 0
    await value(`const e = new Error("x"); e.name = "constructor"; keep(e); e.name = "__proto__"; keep(e)`)
    expect(held[0]).toBeInstanceOf(Error)
    expect(held[1]).toBeInstanceOf(Error)
  })

  test("functions are left out and promises awaited, as in tool arguments; iterators and symbols cannot be passed in", async () => {
    held.length = 0
    await value(`keep({ f: () => 1, n: later(1) }); keep([() => 1, later(2)]); keep(() => 1); keep(later(3))`)
    expect(held).toEqual([{ n: 2 }, [null, 3], undefined, 4])
    expect((await failure(`keep([1].keys())`)).message).toContain("Argument 1 to keep contains an iterator")
    expect((await failure(`keep(Symbol.iterator)`)).message).toContain("Argument 1 to keep contains a symbol")
  })

  test("only interpreter primitives come out", async () => {
    const target = CodeMode.make({
      extensions: [Extension.make({ name: "odd", globals: { sym: () => Symbol("s"), big: () => 10n } })],
    })
    expect((await failure(`sym()`, target)).message).toContain("sym produced a symbol")
    expect((await failure(`big()`, target)).message).toContain("big produced a bigint")
  })

  test("a value that cannot come out carries a location like any built-in error, sync or async", async () => {
    const target = CodeMode.make({
      extensions: [
        Extension.make({ name: "odd", globals: { sym: () => Symbol("s"), later: async () => Symbol("s") } }),
      ],
    })
    expect((await failure(`sym()`, target)).location).toEqual((await failure(`JSON.parse("{")`, target)).location)
    expect((await failure(`await later()`, target)).location).toBeDefined()
  })

  test("a class instance cannot come out", async () => {
    class Other {}
    const target = CodeMode.make({
      extensions: [Extension.make({ name: "odd", globals: { detached: () => new Other() } })],
    })
    expect((await failure(`detached()`, target)).message).toContain("produced an Other, which the program cannot hold")
  })
})

describe("host values with overridden methods still cross as copies", () => {
  const returning = (sample: unknown) =>
    CodeMode.make({
      arrayBuffers: "preserve",
      extensions: [Extension.make({ name: "odd", globals: { sample: () => sample } })],
    })

  // A host object whose own `toString` runs when converted to text, counting the conversions.
  const textual = () => {
    const counter = { conversions: 0 }
    const object = {
      toString() {
        counter.conversions += 1
        return "host text"
      },
    }
    return { counter, object }
  }

  test("an array whose map returns itself is still copied by index, holes and all", async () => {
    const host = [1, , 3, ,]
    Object.defineProperty(host, "map", { value: () => host })
    expect(
      await value(`const x = sample(); x[0] = 99; return [x.length, 1 in x, x[2], 3 in x]`, returning(host)),
    ).toEqual([4, false, 3, false])
    expect(host[0]).toBe(1)
  })

  test("an array whose species hands back a kept array is still copied", async () => {
    const kept = [1, 2]
    const host = [1, 2]
    Object.defineProperty(host, "constructor", {
      value: {
        [Symbol.species]: function () {
          return kept
        },
      },
    })
    expect(await value(`const x = sample(); x[0] = 99; return x`, returning(host))).toEqual([99, 2])
    expect(kept).toEqual([1, 2])
    expect(host).toEqual([1, 2])
  })

  test("an array longer than a program may hold is refused with a clear error", async () => {
    const host: Array<number> = []
    host.length = 2 ** 32 - 1
    expect(
      await value(`try { sample(); return "crossed" } catch (e) { return [e.name, e.message] }`, returning(host)),
    ).toEqual(["RangeError", "sample produced an array of 4294967295 items; at most 10000000 can cross."])
  })

  test("an ArrayBuffer whose species hands back a kept buffer is still copied", async () => {
    const kept = new ArrayBuffer(4)
    const host = new ArrayBuffer(4)
    new Uint8Array(host).set([5, 6])
    Object.defineProperty(host, "constructor", { value: { [Symbol.species]: () => kept } })
    expect(await value(`const x = new Uint8Array(sample()); x[0] = 99; return [x[0], x[1]]`, returning(host))).toEqual([
      99, 6,
    ])
    expect([...new Uint8Array(kept)]).toEqual([0, 0, 0, 0])
    expect([...new Uint8Array(host)]).toEqual([5, 6, 0, 0])
  })

  test("something that only claims to be an ArrayBuffer is refused rather than emptied", async () => {
    const buffer = new ArrayBuffer(4)
    expect(
      await value(
        `try { sample(); return "crossed" } catch (e) { return e.message.includes("cannot hold") }`,
        returning(new Proxy(buffer, {})),
      ),
    ).toBe(true)
  })

  test("an ArrayBuffer whose slice returns itself is still copied", async () => {
    const host = new ArrayBuffer(2)
    new Uint8Array(host).set([1, 2])
    Object.defineProperty(host, "slice", { value: () => host })
    expect(await value(`const x = new Uint8Array(sample()); x[0] = 99; return x[0]`, returning(host))).toBe(99)
    expect([...new Uint8Array(host)]).toEqual([1, 2])
  })

  test("a Date whose getTime is overridden crosses with its real time", async () => {
    const { counter, object } = textual()
    const host = new Date(0)
    Object.defineProperty(host, "getTime", { value: () => object })
    expect(await value(`return sample().getTime()`, returning(host))).toBe(0)
    expect(counter.conversions).toBe(0)
  })

  test("an Error whose message is an object crosses without it", async () => {
    const { counter, object } = textual()
    const host = new Error("x")
    Object.defineProperty(host, "message", { value: object })
    expect(await value(`const e = sample(); return [typeof e.message, e.message]`, returning(host))).toEqual([
      "string",
      "",
    ])
    expect(counter.conversions).toBe(0)
  })

  test("an Error message that is undefined or own and enumerable crosses as text", async () => {
    const missing = new Error("x")
    Object.defineProperty(missing, "message", { value: undefined })
    expect(await value(`const e = sample(); return [e.message, String(e)]`, returning(missing))).toEqual(["", "Error"])
    const own = new Error("x")
    Object.defineProperty(own, "message", { value: { a: 1 }, enumerable: true })
    expect(await value(`return typeof sample().message`, returning(own))).toBe("string")
  })

  test("an Error name that changes between reads cannot reach the host Object prototype", async () => {
    let reads = 0
    const host = new Error("x")
    Object.defineProperty(host, "name", { get: () => (reads++ === 0 ? "TypeError" : "constructor") })
    expect(
      await value(
        `const e = sample(); return [Object.getPrototypeOf(e) === Error.prototype || e instanceof TypeError, typeof Object.getPrototypeOf(e)]`,
        returning(host),
      ),
    ).toEqual([true, "object"])
  })

  test("a host error with an object message thrown while copying is caught with text", async () => {
    const { counter, object } = textual()
    const thrown = new Error("x")
    Object.defineProperty(thrown, "message", { value: object })
    const host = {
      get field() {
        throw thrown
      },
    }
    expect(
      await value(
        `try { sample(); return "crossed" } catch (e) { return [typeof e.message, e.message] }`,
        returning(host),
      ),
    ).toEqual(["string", ""])
    expect(counter.conversions).toBe(0)
  })

  test("a function whose name and length change between reads crosses with text and a count", async () => {
    const { counter, object } = textual()
    const host = () => null
    let names = 0
    let lengths = 0
    Object.defineProperty(host, "name", { get: () => (names++ === 0 ? "safe" : object) })
    Object.defineProperty(host, "length", { get: () => (lengths++ < 2 ? 1 : object) })
    expect(
      await value(`const f = sample(); return [typeof f.name, f.name, typeof f.length, f.length]`, returning(host)),
    ).toEqual(["string", "safe", "number", 1])
    expect(counter.conversions).toBe(0)
  })

  test("a function whose name and length are objects crosses with neither", async () => {
    const { counter, object } = textual()
    const host = () => null
    Object.defineProperty(host, "name", { value: object })
    Object.defineProperty(host, "length", { value: object })
    expect(await value(`const f = sample(); return [f.name, f.length]`, returning(host))).toEqual(["", 0])
    expect(counter.conversions).toBe(0)
  })
})

describe("Effect globals", () => {
  class Session extends Context.Service<Session, { readonly id: string }>()("test/Session") {}
  const sent: Array<string> = []
  const web = Extension.make({
    name: "web",
    globals: {
      fetch: Host.fn(
        (args) =>
          Effect.gen(function* () {
            const session = yield* Session
            sent.push(args[0] as string)
            return { url: args[0], session: session.id }
          }),
        { type: "async" },
      ),
      fail: Host.fn(() => Effect.fail(new RangeError("denied")), { type: "async" }),
      fs: {
        readSync: (path: string) => Session.use((session) => Effect.succeed(`${session.id}:${path}`)),
        failSync: () => Effect.fail(new RangeError("missing")),
      },
    },
  })

  test("the runtime requires what the Effect globals require", () => {
    const runtime = CodeMode.make({ extensions: [web] })
    const provided: CodeMode.Runtime<Session> = runtime
    // @ts-expect-error Session must be provided
    const missing: CodeMode.Runtime<never> = runtime
    expect([provided, missing]).toEqual([runtime, runtime])
    // An explicit tools type argument must name the extensions too, so their requirements are never dropped.
    // @ts-expect-error web is not in the default empty extensions list
    expect(CodeMode.make<{}>({ extensions: [web] })).toBeDefined()
  })

  test("Host.DurableFn and Host.Namespace requirements join the runtime", () => {
    const durable = Extension.make({
      name: "durable",
      globals: {
        job: Host.durableFn({
          start: () => Session.use((session) => Effect.succeed({ id: session.id })),
          wait: (data: { readonly id: string }) =>
            Session.use((session) => Effect.succeed({ id: `${session.id}:${data.id}` })),
          cancel: () => Effect.void,
        }),
        lazy: Host.namespace({
          keys: () => ["id"],
          resolve: () => Host.fn(() => Session.use((session) => Effect.succeed(session.id))),
        }),
      },
    })
    const runtime = CodeMode.make({ extensions: [durable] })
    const provided: CodeMode.Runtime<Session> = runtime
    // @ts-expect-error Session must be provided
    const missing: CodeMode.Runtime<never> = runtime
    expect([provided, missing]).toEqual([runtime, runtime])
  })

  test("an Effect global is a promise that runs with the execution's services", async () => {
    sent.length = 0
    const result = await Effect.runPromise(
      CodeMode.make({ extensions: [web] })
        .execute(`const pending = fetch("https://a.test/"); return [pending instanceof Promise, await pending]`)
        .pipe(Effect.provideService(Session, { id: "ses_1" })),
    )
    expect(result).toMatchObject({ ok: true, value: [true, { url: "https://a.test/", session: "ses_1" }] })
    expect(sent).toEqual(["https://a.test/"])
  })

  test("a failing Effect rejects with the host's error", async () => {
    const result = await Effect.runPromise(
      CodeMode.make({ extensions: [web] })
        .execute(`try { await fail() } catch (e) { return [e instanceof RangeError, e.message] }`)
        .pipe(Effect.provideService(Session, { id: "ses_1" })),
    )
    expect(result).toMatchObject({ ok: true, value: [true, "denied"] })
  })

  test("a synchronous Effect global returns its value, or throws, before the next statement", async () => {
    const result = await Effect.runPromise(
      CodeMode.make({ extensions: [web] })
        .execute(
          `const text = fs.readSync("a")
           try { fs.failSync() } catch (e) { return [text, e instanceof RangeError, e.message] }`,
        )
        .pipe(Effect.provideService(Session, { id: "ses_1" })),
    )
    expect(result).toMatchObject({ ok: true, value: ["ses_1:a", true, "missing"] })
  })

  test("a denying before hook stops the Effect before it runs", async () => {
    sent.length = 0
    const runtime = CodeMode.make({
      extensions: [web],
      hooks: { "extension.before": (call) => Effect.fail(new Error(`${call.name} is not allowed`)) },
    })
    const result = await Effect.runPromise(
      runtime
        .execute(`try { await fetch("https://a.test/") } catch (e) { return e.message }`)
        .pipe(Effect.provideService(Session, { id: "ses_1" })),
    )
    expect(result).toMatchObject({ ok: true, value: "fetch is not allowed" })
    expect(sent).toEqual([])
  })

  test("execute and program().run() close their scope on return, throw, timeout, and interruption", async () => {
    const closed: Array<string> = []
    const started = Deferred.makeUnsafe<void>()
    const scoped = Extension.make({
      name: "scoped",
      globals: {
        open: Host.fn(
          (args) =>
            Effect.gen(function* () {
              const name = args[0] as string
              const scope = yield* Effect.serviceOption(Scope.Scope)
              if (Option.isSome(scope)) {
                yield* Scope.addFinalizer(
                  scope.value,
                  Effect.sync(() => void closed.push(name)),
                )
              }
              return name
            }),
          { type: "async" },
        ),
        hang: Host.fn(() => Deferred.succeed(started, undefined).pipe(Effect.andThen(Effect.never)), { type: "async" }),
      },
    })
    const runtime = CodeMode.make({ extensions: [scoped] })
    const ok = await Effect.runPromise(runtime.execute(`await open("a"); return 1`))
    expect(ok).toMatchObject({ ok: true, value: 1 })
    const err = await Effect.runPromise(runtime.execute(`await open("b"); throw new Error("boom")`))
    expect(err.ok).toBe(false)
    const prog = await Effect.runPromise(runtime.program(`await open("c"); return 2`).run())
    expect(prog).toMatchObject({ ok: true, value: 2 })

    const timedOut = await Effect.runPromise(
      CodeMode.make({ extensions: [scoped], limits: { timeoutMs: 25 } }).execute(`await open("d"); while (true) {}`),
    )
    expect(timedOut).toMatchObject({ ok: false, error: { kind: "TimeoutExceeded" } })

    const interrupted = Effect.runFork(runtime.execute(`await open("e"); await hang()`))
    await Effect.runPromise(Deferred.await(started))
    await Effect.runPromise(Fiber.interrupt(interrupted))
    expect(closed).toEqual(["a", "b", "c", "d", "e"])
  })
})

describe("imports", () => {
  const fs = { readFile: (path: string) => `text of ${path}`, promises: { readFile: async (path: string) => path } }
  const files = Extension.make({ name: "files", globals: { fs } })

  test("import, require, and import() load globals by Node module name, and their functions fire the hooks", async () => {
    const calls: Array<string> = []
    const target = CodeMode.make({
      extensions: [files],
      hooks: { "extension.before": (call) => Effect.sync(() => void calls.push(`${call.extension}:${call.name}`)) },
    })
    expect(
      await value(
        `import fs, { readFile } from "node:fs"
         import * as ns from "fs"
         import { readFile as readAsync } from "fs/promises"
         import { URL } from "url"
         const dynamic = await import("fs")
         return [readFile("a"), fs === require("fs"), ns.default === fs, dynamic === ns,
           await readAsync("b"), new URL("https://a.test/x").pathname, typeof require("crypto").randomUUID]`,
        target,
      ),
    ).toEqual(["text of a", true, true, true, "b", "/x", "function"])
    expect(calls).toEqual(["files:fs.readFile", "files:fs.promises.readFile"])
  })

  test("an extension's module names load its globals, only in runs that get the extension", async () => {
    const bun = Extension.make({
      name: "bun",
      globals: { Bun: { file: (path: string) => ({ name: path }) } },
      modules: { bun: "Bun" },
    })
    const target = CodeMode.make({ extensions: [bun] })
    expect(
      await value(
        `import Loaded, { file } from "bun"
         return [file("a").name, Loaded === Bun, typeof require("bun").file, typeof (await import("bun")).file]`,
        target,
      ),
    ).toEqual(["a", true, "function", "function"])
    const without = await Effect.runPromise(target.execute(`import { file } from "bun"`, undefined, { extensions: [] }))
    expect(without).toMatchObject({ ok: false, error: { message: expect.stringContaining(`Cannot import "bun"`) } })
    expect((await failure(`import { file } from "bun"`)).message).toStartWith(`Error: Cannot import "bun"`)
  })

  test("a later extension's module name wins", async () => {
    const one = Extension.make({ name: "one", globals: { A: { id: () => "a" } }, modules: { shared: "A" } })
    const two = Extension.make({ name: "two", globals: { B: { id: () => "b" } }, modules: { shared: "B" } })
    expect(await value(`return require("shared").id()`, CodeMode.make({ extensions: [one, two] }))).toBe("b")
  })

  test("a module that isn't provided, or a missing export, fails at the import", async () => {
    const target = CodeMode.make({ extensions: [files] })
    expect((await failure(`import yaml from "yaml"`, target)).message).toStartWith(
      `Error: Cannot import "yaml": packages can't be installed here.`,
    )
    expect((await failure(`import ws from "ws"`, target)).message).toStartWith(
      `Error: Cannot import "ws": packages can't be installed here.`,
    )
    expect((await failure(`import x from "./local.js"`, target)).message).toStartWith(
      `Error: Cannot import "./local.js": local files can't be imported.`,
    )
    expect(await value(`try { await import("child_process") } catch (e) { return e.message }`, target)).toStartWith(
      `Cannot import "child_process"`,
    )
    expect((await failure(`import { writeFile } from "fs"`, target)).message).toStartWith(
      `SyntaxError: "fs" has no export named "writeFile".`,
    )
    expect((await failure(`require("fs")`)).message).toStartWith(
      `Error: Cannot import "fs": this runtime doesn't provide it.`,
    )
  })
})

describe("host errors", () => {
  test("a synchronous throw becomes the matching program error", async () => {
    const target = CodeMode.make({
      extensions: [
        Extension.make({
          name: "odd",
          globals: {
            fail: () => {
              throw new RangeError("boom")
            },
          },
        }),
      ],
    })
    expect(await value(`try { fail() } catch (e) { return [e instanceof RangeError, e.message] }`, target)).toEqual([
      true,
      "boom",
    ])
  })

  test("a host Error arrives with its cause and own data; what cannot cross is left behind", async () => {
    class Handle {}
    const target = CodeMode.make({
      extensions: [
        Extension.make({
          name: "fs",
          globals: {
            open: () => {
              const error = Object.assign(new Error("ENOENT: no such file or directory, open 'x'"), {
                code: "ENOENT",
                errno: -2,
                path: "x",
                detail: { retried: true },
                handle: new Handle(),
                retry: () => 1,
              })
              throw new Error("open failed", { cause: error })
            },
          },
        }),
      ],
    })
    expect(
      await value(
        `try { open() } catch (e) {
          const c = e.cause
          return [e.message, Object.keys(e), c instanceof Error, c.code, c.errno, c.path, c.detail, Object.keys(c), c.stack, e.stack]
        }`,
        target,
      ),
    ).toEqual([
      "open failed",
      [],
      true,
      "ENOENT",
      -2,
      "x",
      { retried: true },
      ["code", "errno", "path", "detail"],
      "Error: ENOENT: no such file or directory, open 'x'",
      "Error: open failed\n    at <program>:1:7",
    ])
  })

  test("a thrown or rejected value crosses like a return, so the program catches what was thrown", async () => {
    const reason = { status: 404, nested: { a: 1 } }
    const target = CodeMode.make({
      extensions: [
        Extension.make({
          name: "api",
          globals: {
            reject: async (reason: unknown) => {
              throw reason
            },
            get: async () => Promise.reject(reason),
            boom: () => {
              throw reason
            },
          },
        }),
      ],
    })
    expect(
      await value(
        `try { await reject(new TypeError("bad")) } catch (e) { return [e instanceof TypeError, e.message] }`,
        target,
      ),
    ).toEqual([true, "bad"])
    expect(await value(`try { await reject("plain") } catch (e) { return e }`, target)).toBe("plain")
    expect(await value(`try { await get() } catch (e) { e.status = 0; return e }`, target)).toEqual({
      status: 0,
      nested: { a: 1 },
    })
    expect(await value(`try { boom() } catch (e) { return e.status }`, target)).toBe(404)
    expect(reason.status).toBe(404)
    expect((await failure(`await get()`, target)).message).toBe(
      'Uncaught {"status":404,"nested":{"a":1}}\n    at <program>:1:7',
    )
  })
})

describe("configuration", () => {
  test("extension calls are not tool calls", async () => {
    const limited = CodeMode.make({ extensions: [extension], limits: { maxToolCalls: 0 } })
    const result = await Effect.runPromise(
      limited.execute(`(await fetch("https://a.test/")).json(); return await later(1)`),
    )
    expect(result.ok).toBe(true)
    expect(result.toolCalls).toEqual([])
  })

  test("a result with functions is handed to a tool as its data", async () => {
    const tools = CodeMode.make({
      extensions: [extension],
      tools: {
        echo: Tool.make({
          description: "Echo",
          input: Schema.Struct({ v: Schema.Unknown }),
          output: Schema.Unknown,
          execute: (input) => Effect.succeed(input.v),
        }),
      },
    })
    expect(await value(`return await tools.echo({ v: await fetch("https://a.test/") })`, tools)).toEqual({
      status: 200,
      ok: true,
      headers: {},
      handlers: [null],
    })
    expect(
      await value(
        `const { status, ok } = await fetch("https://a.test/"); return await tools.echo({ v: { status, ok } })`,
        tools,
      ),
    ).toEqual({ status: 200, ok: true })
  })

  test("a run can get only some of the runtime's extensions", async () => {
    const files = Extension.make({ name: "files", globals: { read: () => "text" } })
    const target = CodeMode.make({ extensions: [extension, files] })
    expect(await value(`return [typeof read, typeof later]`, target)).toEqual(["function", "function"])
    const only = await Effect.runPromise(
      target.execute(`return [typeof read, typeof later, await later(1)]`, undefined, { extensions: [extension] }),
    )
    expect(only).toMatchObject({ ok: true, value: ["undefined", "function", 2] })
    const none = await Effect.runPromise(
      target.execute(`return [typeof read, typeof later]`, undefined, { extensions: [] }),
    )
    expect(none).toMatchObject({ ok: true, value: ["undefined", "undefined"] })
    expect(() =>
      target.program(`1`, undefined, { extensions: [Extension.make({ name: "other", globals: { f: () => 1 } })] }),
    ).toThrow(`Extension "other" isn't one this runtime was made with.`)
  })

  test("a global may be plain data, such as a path separator", async () => {
    const target = CodeMode.make({
      extensions: [Extension.make({ name: "path", globals: { sep: "/", nested: { delimiter: ":" } } })],
    })
    expect(await value(`return [sep, nested.delimiter]`, target)).toEqual(["/", ":"])
  })

  test("a global may not shadow a built-in or another extension", () => {
    expect(() => CodeMode.make({ extensions: [Extension.make({ name: "web", globals: { URL: () => 1 } })] })).toThrow(
      'Extension "web" global "URL" is already defined.',
    )
    expect(() =>
      CodeMode.make({ extensions: [extension, Extension.make({ name: "again", globals: { fetch: () => 1 } })] }),
    ).toThrow('Extension "again" global "fetch" is already defined.')
  })
})
