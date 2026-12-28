import { describe, expect, test } from "bun:test"
import { Deferred, Effect, Fiber, Schema } from "effect"
import { CodeMode, Extension, Tool } from "../src/index.js"

// `__scoped[scope].<path>(...)`: `tools.<path>(...)` with the scope in the tool's context.

const Value = Schema.Struct({ value: Schema.Number })

type Seen = { readonly phase: string; readonly key: string; readonly scope: string | undefined }

/**
 * A plain, an idempotent, and a durable tool under one namespace, each recording the context of every phase. With
 * `held`, the idempotent call and the durable `wait` stay in flight until `release`.
 */
const recorder = (options: { readonly held?: boolean } = {}) => {
  const seen: Array<Seen> = []
  const reached = Deferred.makeUnsafe<void>()
  const gate = Deferred.makeUnsafe<void>()
  const record = (phase: string, context: Tool.ToolContext) => {
    seen.push({ phase, key: context.key, scope: context.scope })
  }
  const hold = options.held ? Effect.andThen(Deferred.succeed(reached, undefined), Deferred.await(gate)) : Effect.void
  return {
    seen,
    /** Resolves once a held phase is running. */
    reached: Effect.runPromise(Deferred.await(reached)),
    release: () => Effect.runPromise(Deferred.succeed(gate, undefined)),
    tools: {
      kit: {
        plain: Tool.make({
          description: "Plain",
          input: Value,
          output: Value,
          execute: (input, context) => Effect.sync(() => record("plain", context)).pipe(Effect.as(input)),
        }),
        again: Tool.make({
          description: "Idempotent",
          input: Value,
          output: Value,
          execute: Tool.idempotent((input, context) =>
            Effect.sync(() => record(context.again ? "again" : "first", context)).pipe(
              Effect.andThen(hold),
              Effect.as(input),
            ),
          ),
        }),
        job: Tool.make({
          description: "Durable",
          input: Value,
          output: Value,
          execute: Tool.durable({
            start: (input, context) => Effect.sync(() => record("start", context)).pipe(Effect.as(input)),
            wait: (data, context) =>
              Effect.sync(() => record("wait", context)).pipe(Effect.andThen(hold), Effect.as(data)),
            cancel: (_data, context) => Effect.sync(() => record("cancel", context)),
          }),
        }),
      },
    },
  }
}

const run = (runtime: CodeMode.Runtime, code: string, bindings?: Readonly<Record<string, CodeMode.DataValue>>) =>
  Effect.runPromise(runtime.program(code, bindings, { runId: "r" }).run())

const suspend = async (program: CodeMode.Program) => {
  const outcome = await Effect.runPromise(program.suspend())
  if (outcome.ok !== "suspended") throw new Error(`expected a suspended run, got ${JSON.stringify(outcome)}`)
  return CodeMode.toBytes(outcome.state)
}

describe("scoped tools", () => {
  test("a scoped call passes its scope to every kind of tool, and a plain call beside it passes none", async () => {
    const kit = recorder()
    const result = await run(
      CodeMode.make({ tools: kit.tools }),
      `const inner = __scoped[token]
       const results = await Promise.all([
         inner.kit.plain({ value: 0 }), tools.kit.plain({ value: 1 }), __scoped.other.kit.plain({ value: 2 }),
         inner.kit.again({ value: 3 }), tools.kit.again({ value: 4 }),
         inner.kit.job({ value: 5 }), tools.kit.job({ value: 6 }),
       ])
       return results.map((result) => result.value)`,
      { token: "tok.1" },
    )
    expect(result).toMatchObject({ ok: true, value: [0, 1, 2, 3, 4, 5, 6] })
    expect(kit.seen.toSorted((left, right) => left.key.localeCompare(right.key))).toEqual([
      { phase: "plain", key: "r:0", scope: "tok.1" },
      { phase: "plain", key: "r:1", scope: undefined },
      { phase: "plain", key: "r:2", scope: "other" },
      { phase: "first", key: "r:3", scope: "tok.1" },
      { phase: "first", key: "r:4", scope: undefined },
      { phase: "start", key: "r:5", scope: "tok.1" },
      { phase: "wait", key: "r:5", scope: "tok.1" },
      { phase: "start", key: "r:6", scope: undefined },
      { phase: "wait", key: "r:6", scope: undefined },
    ])
  })

  test("hooks, tool-call rows, the call budget, and failures are the same for scoped and plain calls", async () => {
    const observe = async (root: string) => {
      const kit = recorder()
      const events: Array<unknown> = []
      const runtime = CodeMode.make({
        tools: kit.tools,
        limits: { maxToolCalls: 5 },
        hooks: {
          "tool.before": (call) =>
            Effect.sync(() => void events.push({ at: "before", ...call })).pipe(
              Effect.andThen(call.name === "kit.plain" ? Effect.fail(new Error("denied")) : Effect.void),
            ),
          "tool.after": (call, result) => Effect.sync(() => void events.push({ at: "after", ...call, result })),
        },
      })
      const result = await run(
        runtime,
        `const root = ${root}
         const caught = []
         const attempt = async (call) => { try { caught.push(await call()) } catch (error) { caught.push(error.message) } }
         await attempt(() => root.kit.again({ value: 1 }))
         await attempt(() => root.kit.job({ value: 2 }))
         await attempt(() => root["kit.job"]({ value: 3 }))
         await attempt(() => root.kit.plain({ value: 4 }))
         await attempt(() => root.kit.again({ value: "bad" }))
         await attempt(() => root.kit.missing({}))
         await attempt(() => root.kit({}))
         await attempt(() => root.search("Durable"))
         await attempt(() => root.kit.again({ value: 6 }))
         return { caught, keys: Object.keys(root.kit) }`,
      )
      return { result, events }
    }
    const scoped = await observe("__scoped.token")
    expect(scoped).toEqual(await observe("tools"))
    expect(scoped.result.ok).toBe(true)
    if (scoped.result.ok !== true) return
    expect(scoped.result.toolCalls.map((call) => call.name)).toEqual([
      "kit.again",
      "kit.job",
      "kit.job",
      "kit.plain",
      "search",
    ])
    expect(JSON.stringify(scoped.result.value)).toContain("exceeded its tool-call limit of 5")
    expect(JSON.stringify(scoped.result.value)).toContain("denied")
  })

  test("an unlisted tool gets the scope too", async () => {
    const kit = recorder()
    const runtime = CodeMode.make({
      unlisted: (path) => (path === "hidden.tool" ? { tool: kit.tools.kit.plain } : undefined),
    })
    expect(
      await run(runtime, `await __scoped.token.hidden.tool({ value: 1 }); await tools.hidden.tool({ value: 2 })`),
    ).toMatchObject({ ok: true })
    expect(kit.seen.map((item) => item.scope)).toEqual(["token", undefined])
  })

  test("a suspended scoped call resumes in a fresh runtime with the same scope", async () => {
    const code = `const [a, b, c] = await Promise.all([
      __scoped[token].kit.job({ value: 1 }), tools.kit.job({ value: 2 }), __scoped[token].kit.again({ value: 3 }),
    ])
    const later = await __scoped[token].kit.plain({ value: 4 })
    return [a.value, b.value, c.value, later.value]`
    const first = recorder({ held: true })
    const program = CodeMode.make({ tools: first.tools }).program(code, { token: "tok" }, { runId: "r" })
    const fiber = Effect.runFork(program.run())
    await first.reached
    const state = await suspend(program)
    await Effect.runPromise(Fiber.join(fiber))
    expect(first.seen.filter((item) => item.phase === "cancel")).toEqual([])

    const second = recorder()
    const resumed = await Effect.runPromise(CodeMode.make({ tools: second.tools }).resume(state).run())
    expect(resumed).toMatchObject({
      ok: true,
      value: [1, 2, 3, 4],
      toolCalls: [{ name: "kit.job" }, { name: "kit.job" }, { name: "kit.again" }, { name: "kit.plain" }],
    })
    expect(second.seen).toEqual([
      { phase: "wait", key: "r:0", scope: "tok" },
      { phase: "wait", key: "r:1", scope: undefined },
      { phase: "again", key: "r:2", scope: "tok" },
      { phase: "plain", key: "r:3", scope: "tok" },
    ])
  })

  test("cancel gets the scope on an abort, before and after a resume", async () => {
    const code = `await Promise.all([__scoped.tok.kit.job({ value: 1 }), tools.kit.job({ value: 2 })])`
    const cancelled = (seen: ReadonlyArray<Seen>) => seen.filter((item) => item.phase === "cancel")
    const expected = [
      { phase: "cancel", key: "r:0", scope: "tok" },
      { phase: "cancel", key: "r:1", scope: undefined },
    ]
    const abort = async (
      kit: ReturnType<typeof recorder>,
      program: CodeMode.Program<never, CodeMode.SnapshotError>,
    ) => {
      const fiber = Effect.runFork(program.run())
      await kit.reached
      await Effect.runPromise(Fiber.interrupt(fiber))
    }

    const direct = recorder({ held: true })
    await abort(direct, CodeMode.make({ tools: direct.tools }).program(code, undefined, { runId: "r" }))
    expect(cancelled(direct.seen)).toEqual(expected)

    const first = recorder({ held: true })
    const program = CodeMode.make({ tools: first.tools }).program(code, undefined, { runId: "r" })
    const fiber = Effect.runFork(program.run())
    await first.reached
    const state = await suspend(program)
    await Effect.runPromise(Fiber.join(fiber))
    const second = recorder({ held: true })
    await abort(second, CodeMode.make({ tools: second.tools }).resume(state))
    expect(cancelled(first.seen)).toEqual([])
    expect(cancelled(second.seen)).toEqual(expected)
  })

  test("work whose start is interrupted once it has data is cancelled with the scope", async () => {
    const cancelled: Array<Tool.ToolContext> = []
    const runtime = CodeMode.make({
      tools: {
        job: Tool.make({
          description: "Interrupted while its data is saved",
          input: Value,
          execute: Tool.durable({
            // The interrupt lands as the data is turned into JSON: after start's work, before the call counts as started.
            start: () =>
              Effect.withFiber((fiber) =>
                Effect.succeed({
                  toJSON: () => {
                    fiber.interruptUnsafe()
                    return { id: 1 }
                  },
                } as unknown as Schema.Json),
              ),
            wait: () => Effect.never,
            cancel: (_data, context) => Effect.sync(() => void cancelled.push(context)),
          }),
        }),
      },
    })
    await run(runtime, `await __scoped.tok.job({ value: 1 })`).catch(() => undefined)
    expect(cancelled).toEqual([{ key: "r:0", scope: "tok" }])
  })

  test("scopes named like prototype members are ordinary scopes", async () => {
    const scopes = ["__proto__", "constructor", "toString", "hasOwnProperty", "undefined", ""]
    const kit = recorder()
    const result = await run(
      CodeMode.make({ tools: kit.tools }),
      `for (const scope of [...scopes, ...scopes]) await __scoped[scope].kit.job({ value: 1 })
       await __scoped.__proto__.kit.plain({ value: 1 })
       await tools.kit.job({ value: 1 })
       return ({}).kit === undefined`,
      { scopes },
    )
    expect(result).toMatchObject({ ok: true, value: true })
    expect(kit.seen.filter((item) => item.phase === "wait").map((item) => item.scope)).toEqual([
      ...scopes,
      ...scopes,
      undefined,
    ])
    expect(kit.seen.find((item) => item.phase === "plain")?.scope).toBe("__proto__")
  })

  test("the global is always there, lists no scopes, and can't be taken by an extension", async () => {
    expect(
      await run(
        CodeMode.make(),
        `let message; try { __scoped.a() } catch (error) { message = error.message }
        return { type: typeof __scoped.a.b, keys: Object.keys(__scoped), message }`,
      ),
    ).toMatchObject({ ok: true, value: { type: "function", keys: [], message: "tools is not a function." } })
    expect(() =>
      CodeMode.make({ extensions: [Extension.make({ name: "taken", globals: { __scoped: () => 1 } })] }),
    ).toThrow('Extension "taken" global "__scoped" is already defined.')
  })
})
