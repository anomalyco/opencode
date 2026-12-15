import { describe, expect, test } from "bun:test"
import { Context, Effect, Fiber, Schema } from "effect"
import { CodeMode, Extension, Host, Tool } from "../src/index.js"

// Suspending a run, saving its state, and resuming it in a brand-new runtime.

const Value = Schema.Struct({ value: Schema.Number })

/** How many tool calls a saved run had admitted, from the run's metadata. */
const admitted = (state: CodeMode.Snapshot) => (state.header.metadata as { calls: Array<unknown> }).calls.length

/** Runs a program in a fiber of its own: its outcome, and a way to suspend it. */
const background = <E>(program: CodeMode.Program<never, E>) => {
  const fiber = Effect.runFork(program.run())
  return { program, result: Fiber.join(fiber), suspend: program.suspend() }
}

/** Why resuming a state fails. */
const refusal = (resumed: CodeMode.Program<never, CodeMode.SnapshotError>) =>
  Effect.runPromise(Effect.flip(resumed.run()))

/** Why a suspend fails. */
const blocked = (execution: { readonly suspend: Effect.Effect<unknown, CodeMode.SuspendError> }) =>
  Effect.runPromise(Effect.flip(execution.suspend))

/** A promise and its resolver, for host work a test finishes by hand. */
const latch = <A = void>() => {
  let resolve!: (value: A) => void
  const promise = new Promise<A>((done) => (resolve = done))
  return { promise, resolve }
}

/** A tool that announces each call and waits for the test to answer it. */
const manual = () => {
  const calls: Array<{ input: number; answer: (value: number) => void }> = []
  const counted: Array<{ count: number; reached: () => void }> = []
  let called = latch()
  const tool = Tool.make({
    description: "Waits for the test",
    input: Value,
    output: Value,
    execute: (input) =>
      Effect.callback<{ value: number }>((resume) => {
        calls.push({ input: input.value, answer: (value) => resume(Effect.succeed({ value })) })
        called.resolve()
        counted.filter((waiter) => waiter.count <= calls.length).forEach((waiter) => waiter.reached())
      }),
  })
  return {
    tool,
    calls,
    called: () => called.promise,
    /** Resolves once the tool has been called `count` times. */
    calledTimes: (count: number) => {
      if (calls.length >= count) return Promise.resolve()
      const reached = latch()
      counted.push({ count, reached: reached.resolve })
      return reached.promise
    },
    reset: () => {
      called = latch()
    },
  }
}

/** A tool that doubles its input immediately and signals when called. */
const stepTool = () => {
  let called = latch()
  const tool = Tool.make({
    description: "Doubles",
    input: Value,
    output: Value,
    execute: (input) =>
      Effect.sync(() => {
        called.resolve()
        return { value: input.value * 2 }
      }),
  })
  return {
    tool,
    called: () => called.promise,
    reset: () => {
      called = latch()
    },
  }
}

/** An idempotent tool that announces each attempt and waits for the test to answer it. */
const idempotentManual = () => {
  const attempts: Array<{
    input: number
    key: string
    interrupted: boolean
    answer: (value: number) => void
  }> = []
  let called = latch()
  const tool = Tool.make({
    description: "Safe to rerun",
    input: Value,
    output: Value,
    execute: Tool.idempotent((input, { key }) =>
      Effect.callback<{ value: number }>((resume) => {
        const entry = {
          input: input.value,
          key,
          interrupted: false,
          answer: (value: number) => resume(Effect.succeed({ value })),
        }
        attempts.push(entry)
        called.resolve()
        return Effect.sync(() => {
          entry.interrupted = true
        })
      }),
    ),
  })
  return {
    tool,
    attempts,
    called: () => called.promise,
    reset: () => {
      called = latch()
    },
  }
}

/** A durable tool over an in-memory job table that outlives any one run, as a subagent or job supervisor would. */
const durableJobs = (options: { startGate?: Promise<void> } = {}) => {
  const jobs = new Map<
    string,
    { input: number; result: ReturnType<typeof latch<number>>; cancelled: number; savedData: Array<unknown> }
  >()
  const log: Array<string> = []
  let started = latch()
  let waiting = latch()
  const tool = Tool.make({
    description: "Runs a durable job",
    input: Value,
    output: Value,
    execute: Tool.durable({
      start: (input, { key }) =>
        Effect.gen(function* () {
          log.push(`start ${key}`)
          jobs.set(key, { input: input.value, result: latch<number>(), cancelled: 0, savedData: [] })
          started.resolve()
          if (options.startGate !== undefined) yield* Effect.promise(() => options.startGate!)
          return { job: key, meta: { input: input.value, tags: ["a", "b"] } }
        }),
      wait: (data, { key }) =>
        Effect.promise(() => {
          log.push(`wait ${key} ${data.job}`)
          const job = jobs.get(data.job)!
          job.savedData.push(data)
          waiting.resolve()
          return job.result.promise.then((value) => ({ value }))
        }),
      cancel: ({ job }) =>
        Effect.sync(() => {
          log.push(`cancel ${job}`)
          jobs.get(job)!.cancelled += 1
        }),
    }),
  })
  return {
    tool,
    jobs,
    log,
    started: () => started.promise,
    waiting: () => waiting.promise,
    finish: (key: string, value: number) => jobs.get(key)!.result.resolve(value),
    reset: () => {
      started = latch()
      waiting = latch()
    },
  }
}

const suspendedOf = (outcome: CodeMode.Result | CodeMode.Suspended): CodeMode.Suspended => {
  if (outcome.ok !== "suspended") throw new Error(`expected a suspended run, got ${JSON.stringify(outcome)}`)
  return outcome
}

/** Runs `code` until `step` has completed and the VM is yielding at a slice boundary with no host call running. */
/**
 * A host global the guest spins on, `while (held()) {}`, so a suspend lands inside the loop. It answers true until a
 * suspend has landed, so the resumed run leaves the loop. Resuming runtimes need `hold.extension` too.
 */
const holding = () => {
  const entered = latch()
  let held = true
  return {
    extension: Extension.make({
      name: "hold",
      globals: {
        held: () => {
          entered.resolve()
          return held
        },
      },
    }),
    /** Resolves once the guest is spinning. */
    entered: () => entered.promise,
    /** Suspends the run and lets the resumed one leave the loop. */
    suspend: <A, E>(suspend: Effect.Effect<A, E>) =>
      suspend.pipe(
        Effect.tap(() =>
          Effect.sync(() => {
            held = false
          }),
        ),
      ),
  }
}

const suspendBetweenCalls = async (
  code: string,
  options: {
    readonly extensions?: ReadonlyArray<Extension.Extension>
    readonly limits?: CodeMode.ExecutionLimits
  } = {},
) => {
  const step = stepTool()
  const hold = holding()
  const runtime = CodeMode.make({
    tools: { step: step.tool },
    extensions: [...(options.extensions ?? []), hold.extension],
    ...(options.limits ? { limits: options.limits } : {}),
  })
  const program = background(runtime.program(code))
  await hold.entered()
  return { step, hold, runtime, run: { ...program, suspend: hold.suspend(program.suspend) } }
}

describe("suspend", () => {
  test("a suspend fails while a tool, search, or an extension call is running, and the run goes on", async () => {
    const slow = manual()
    const searching = latch()
    const searched = latch()
    const fetched = latch<string>()
    const fetching = latch()
    const hookGate = latch()
    const hooked = latch()
    const extension = Extension.make({
      name: "web",
      globals: {
        fetch: async (url: string) => {
          fetching.resolve()
          return `${url} ${await fetched.promise}`
        },
        now: () => 7,
      },
    })
    const runtime = CodeMode.make({
      tools: { slow: slow.tool },
      extensions: [extension],
      hooks: {
        "tool.before": (call) =>
          call.name === "search"
            ? Effect.promise(() => {
                searching.resolve()
                return searched.promise
              })
            : Effect.void,
        "extension.before": (call) =>
          call.name === "now"
            ? Effect.promise(() => {
                hooked.resolve()
                return hookGate.promise
              })
            : Effect.void,
      },
    })
    const cases: ReadonlyArray<
      readonly [
        name: string,
        code: string,
        running: () => Promise<void>,
        release: () => void,
        path: string,
        value: unknown,
      ]
    > = [
      [
        "a tool",
        `return (await tools.slow({ value: 1 })).value`,
        slow.called,
        () => slow.calls[0]!.answer(5),
        "tools.slow",
        5,
      ],
      [
        "search",
        `return (await search({ query: "slow" })).items.length`,
        () => searching.promise,
        () => searched.resolve(),
        "search",
        1,
      ],
      [
        "an async extension function",
        `return await fetch("https://a.test/")`,
        () => fetching.promise,
        () => fetched.resolve("ok"),
        "fetch",
        "https://a.test/ ok",
      ],
      [
        "a synchronous extension function",
        `return now() + 1`,
        () => hooked.promise,
        () => hookGate.resolve(),
        "now",
        8,
      ],
    ]
    for (const [name, code, running, release, path, value] of cases) {
      const run = background(runtime.program(code, undefined, { runId: "b" }))
      await running()
      const error = await blocked(run)
      expect(error, name).toBeInstanceOf(CodeMode.SuspendError)
      expect(error.running, name).toEqual([{ key: "b:0", path }])
      expect(error.message, name).toBe(`The run can't be suspended while ${path} is running.`)
      release()
      expect(await Effect.runPromise(run.result), name).toMatchObject({ ok: true, value })
    }
  })

  test("every running call that blocks a suspend is named", async () => {
    const slow = manual()
    const run = background(
      CodeMode.make({ tools: { slow: slow.tool, "a-b": { work: slow.tool } } }).program(
        `return await Promise.all([tools["a-b"].work({ value: 1 }), tools.slow({ value: 2 })])`,
        undefined,
        { runId: "n" },
      ),
    )
    await slow.calledTimes(2)
    expect((await blocked(run)).running).toEqual([
      { key: "n:0", path: 'tools["a-b"].work' },
      { key: "n:1", path: "tools.slow" },
    ])
  })
})

describe("resume", () => {
  const suspendAt = async (code: string, extensions: ReadonlyArray<Extension.Extension> = []) => {
    const { step, hold, run } = await suspendBetweenCalls(code, { extensions })
    return { step, hold, suspended: suspendedOf(await Effect.runPromise(run.suspend)) }
  }

  test("a resumed run keeps the limits it was saved with", async () => {
    const { step, hold, run } = await suspendBetweenCalls(
      `await tools.step({ value: 1 }); while (held()) {} await tools.step({ value: 2 }); await tools.step({ value: 3 }); return "done"`,
      { limits: { maxToolCalls: 2, maxOutputBytes: 10 } },
    )
    const suspended = suspendedOf(await Effect.runPromise(run.suspend))
    expect(suspended.state.header.limits).toEqual({ timeoutMs: null, maxOutputBytes: 10, maxValueDepth: 256 })
    expect(suspended.state.header.metadata).toMatchObject({ maxToolCalls: 2 })
    // The resuming runtime has no limits of its own; the saved ones apply.
    const result = await Effect.runPromise(
      background(CodeMode.make({ tools: { step: step.tool }, extensions: [hold.extension] }).resume(suspended.state))
        .result,
    )
    expect(result).toMatchObject({ ok: false, error: { kind: "ToolCallLimitExceeded" } })

    const {
      step: step2,
      hold: hold2,
      run: long,
    } = await suspendBetweenCalls(`await tools.step({ value: 1 }); while (held()) {} return "x".repeat(100)`, {
      limits: { maxOutputBytes: 10 },
    })
    const saved = suspendedOf(await Effect.runPromise(long.suspend))
    expect(
      await Effect.runPromise(
        background(CodeMode.make({ tools: { step: step2.tool }, extensions: [hold2.extension] }).resume(saved.state))
          .result,
      ),
    ).toMatchObject({ ok: true, truncated: true })
  })

  test("active time and tool calls count across resumes", async () => {
    const step = stepTool()
    const runtime = CodeMode.make({ tools: { step: step.tool }, limits: { timeoutMs: 300 } })
    const run = background(
      runtime.program(`
        await tools.step({ value: 1 })
        const started = Date.now()
        while (Date.now() - started < 220) {}
        const again = Date.now()
        while (Date.now() - again < 200) {}
        return "done"`),
    )
    await step.called()
    await Bun.sleep(210)
    const suspended = suspendedOf(await Effect.runPromise(run.suspend))
    expect(suspended.state.header.budget.activeMs).toBeGreaterThanOrEqual(200)
    expect(admitted(suspended.state)).toBe(1)
    // 200ms were used before the suspend; the next 200ms of work go past the 300ms limit.
    const timedOut = await Effect.runPromise(background(runtime.resume(suspended.state)).result)
    expect(timedOut).toMatchObject({ ok: false, error: { kind: "TimeoutExceeded" }, toolCalls: [{ name: "step" }] })
  })

  test("a run started with some of the runtime's extensions resumes with the same ones, in any order", async () => {
    const now = Extension.make({ name: "now", globals: { now: () => 7 } })
    const later = Extension.make({ name: "later", globals: { later: () => 8 } })
    const unused = Extension.make({ name: "unused", globals: { unused: () => 1 } })
    const step = stepTool()
    const hold = holding()
    const runtime = CodeMode.make({ tools: { step: step.tool }, extensions: [now, later, unused, hold.extension] })
    const run = background(
      runtime.program(
        `await tools.step({ value: 1 }); while (held()) {} return [now(), later(), typeof unused]`,
        undefined,
        { extensions: [later, hold.extension, now] },
      ),
    )
    await hold.entered()
    const state = suspendedOf(await Effect.runPromise(hold.suspend(run.suspend))).state
    expect((await refusal(runtime.resume(state))).message).toMatch("saved by a runtime with other host globals")
    expect((await refusal(runtime.resume(state, { extensions: [now, hold.extension] }))).message).toMatch(
      "saved by a runtime with other host globals",
    )
    expect(
      await Effect.runPromise(
        background(runtime.resume(state, { extensions: [hold.extension, now, later, now] })).result,
      ),
    ).toMatchObject({ ok: true, value: [7, 8, "undefined"] })
  })

  test("a state is refused by another build, other extensions, or a changed source", async () => {
    const { hold, suspended } = await suspendAt(`await tools.step({ value: 1 }); while (held()) {} return 1`)
    const state = suspended.state
    const header = state.header
    const runtime = CodeMode.make({ tools: {}, extensions: [hold.extension] })
    expect((await refusal(runtime.resume({ ...state, header: { ...header, build: "0.0.0+0" } }))).message).toMatch(
      /saved by another psychoscript build \(0\.0\.0\+0\)/,
    )
    const other = CodeMode.make({ extensions: [Extension.make({ name: "x", globals: { f: () => 1 } })] })
    expect((await refusal(other.resume(state))).message).toMatch("saved by a runtime with other host globals")
    const source = header.sources[0]!
    expect(
      (
        await refusal(
          runtime.resume({ ...state, header: { ...header, sources: [{ ...source, code: `${source.code} ` }] } }),
        )
      ).message,
    ).toBe("Source main does not match its hash.")
    expect(await refusal(runtime.resume(new TextEncoder().encode("{")))).toBeInstanceOf(CodeMode.SnapshotError)
    expect((await refusal(runtime.resume({ ...state, records: [{ t: "Nope" }] }))).message).toMatch("Invalid snapshot")
  })

  test("a function an extension returned is lost on resume, and calling it fails clearly", async () => {
    const extension = Extension.make({
      name: "maker",
      globals: {
        make: () =>
          function inc(x: number) {
            return x + 1
          },
      },
    })
    const { step, hold, suspended } = await suspendAt(
      `
      const inc = make()
      const before = inc(1)
      await tools.step({ value: 0 })
      while (held()) {}
      try {
        return { before, after: inc(1) }
      } catch (error) {
        return { before, error: String(error) }
      }`,
      [extension],
    )
    const outcome = await Effect.runPromise(
      background(
        CodeMode.make({ tools: { step: step.tool }, extensions: [extension, hold.extension] }).resume(suspended.state),
      ).result,
    )
    expect(outcome).toMatchObject({
      ok: true,
      value: {
        before: 2,
        error:
          "TypeError: The function inc came from the host and was lost when the run was suspended; get it again after resuming.",
      },
    })
  })
})

describe("idempotent and durable tools", () => {
  test("an idempotent tool in flight can be suspended, is interrupted without firing after, and reruns on resume with the same key", async () => {
    const read = idempotentManual()
    const events: Array<string> = []
    const hooks: CodeMode.Hooks = {
      "tool.before": (call) => Effect.sync(() => void events.push(`before ${call.name} ${call.key}`)),
      "tool.after": (call, result) =>
        Effect.sync(() => void events.push(`after ${call.name} ${call.key} ${result.status}`)),
    }
    const code = `
      const a = await tools.read({ value: 20 })
      const b = await tools.read({ value: 22 })
      return a.value + b.value`
    const run = background(
      CodeMode.make({ tools: { read: read.tool }, hooks }).program(code, undefined, { runId: "rr" }),
    )
    await read.called()
    expect(read.attempts).toHaveLength(1)
    expect(read.attempts[0]!.key).toBe("rr:0")

    const suspended = suspendedOf(await Effect.runPromise(run.suspend))
    expect(suspendedOf(await Effect.runPromise(run.result))).toBe(suspended)
    expect(read.attempts[0]!.interrupted).toBe(true)
    // Detaching to suspend does not fire tool.after with interrupted.
    expect(events).toEqual(["before read rr:0"])

    // This wire shape is part of RUN_STATE_VERSION in packages/core/src/codemode/tool.ts.
    expect(suspended.state.header.metadata).toEqual({
      maxToolCalls: null,
      calls: [{ name: "read", key: "rr:0" }],
      before: ["rr:0"],
    })

    read.reset()
    const resumed = background(
      CodeMode.make({ tools: { read: read.tool }, hooks }).resume(CodeMode.toBytes(suspended.state)),
    )
    await read.called()
    expect(read.attempts).toHaveLength(2)
    expect(read.attempts[1]!.key).toBe("rr:0")

    read.reset()
    read.attempts[1]!.answer(20)
    await read.called()
    expect(read.attempts[2]!.key).toBe("rr:1")
    read.attempts[2]!.answer(22)

    const outcome = await Effect.runPromise(resumed.result)
    expect(outcome).toEqual({
      ok: true,
      value: 42,
      toolCalls: [{ name: "read" }, { name: "read" }],
    })
    expect(events).toEqual([
      "before read rr:0",
      "after read rr:0 success",
      "before read rr:1",
      "after read rr:1 success",
    ])
  })

  test("maxToolCalls is not double-counted when an idempotent call runs again on resume", async () => {
    const read = idempotentManual()
    const runtime = () =>
      CodeMode.make({
        tools: { read: read.tool },
        limits: { maxToolCalls: 1 },
      })
    const run = background(
      runtime().program(`return (await tools.read({ value: 7 })).value`, undefined, { runId: "lim" }),
    )
    await read.called()
    const suspended = suspendedOf(await Effect.runPromise(run.suspend))
    expect(admitted(suspended.state)).toBe(1)

    read.reset()
    const resumed = background(runtime().resume(CodeMode.toBytes(suspended.state)))
    await read.called()
    read.attempts[1]!.answer(7)
    expect(await Effect.runPromise(resumed.result)).toEqual({
      ok: true,
      value: 7,
      toolCalls: [{ name: "read" }],
    })

    // A second call after the idempotent call completes still trips the limit of 1.
    read.reset()
    const twoCalls = background(
      runtime().program(
        `const first = await tools.read({ value: 1 }); const second = await tools.read({ value: 2 }); return first.value + second.value`,
        undefined,
        { runId: "lim2" },
      ),
    )
    await read.called()
    const suspendedTwo = suspendedOf(await Effect.runPromise(twoCalls.suspend))
    read.reset()
    const resumedTwo = background(runtime().resume(CodeMode.toBytes(suspendedTwo.state)))
    await read.called()
    read.attempts[read.attempts.length - 1]!.answer(1)
    expect(await Effect.runPromise(resumedTwo.result)).toMatchObject({
      ok: false,
      error: { kind: "ToolCallLimitExceeded" },
      toolCalls: [{ name: "read" }],
    })
  })

  test("a durable tool refuses suspend during start, allows it once started, and calls wait(data) on resume", async () => {
    const gate = latch()
    const jobs = durableJobs({ startGate: gate.promise })
    const events: Array<string> = []
    const hooks: CodeMode.Hooks = {
      "tool.before": (call) => Effect.sync(() => void events.push(`before ${call.key}`)),
      "tool.after": (call, result) => Effect.sync(() => void events.push(`after ${call.key} ${result.status}`)),
    }
    const code = `
      const log = ["before"]
      const a = await tools.job({ value: 41 })
      log.push("after " + a.value)
      return { log, total: a.value + 1 }`
    const run = background(
      CodeMode.make({ tools: { job: jobs.tool }, hooks }).program(code, undefined, { runId: "rec" }),
    )
    await jobs.started()
    const duringStart = await blocked(run)
    expect(duringStart.running).toEqual([{ key: "rec:0", path: "tools.job" }])

    gate.resolve()
    await jobs.waiting()
    const suspended = suspendedOf(await Effect.runPromise(run.suspend))
    expect(suspendedOf(await Effect.runPromise(run.result))).toBe(suspended)
    expect(jobs.jobs.get("rec:0")!.cancelled).toBe(0)
    expect(events).toEqual(["before rec:0"])

    jobs.reset()
    const bytes = CodeMode.toBytes(suspended.state)
    const resumed = background(CodeMode.make({ tools: { job: jobs.tool }, hooks }).resume(bytes))
    await jobs.waiting()
    // The data survived serialization to bytes and was passed to wait(data) without running start again.
    expect(jobs.log).toEqual(["start rec:0", "wait rec:0 rec:0", "wait rec:0 rec:0"])
    expect(jobs.jobs.get("rec:0")!.savedData).toEqual([
      { job: "rec:0", meta: { input: 41, tags: ["a", "b"] } },
      { job: "rec:0", meta: { input: 41, tags: ["a", "b"] } },
    ])
    jobs.finish("rec:0", 41)
    expect(await Effect.runPromise(resumed.result)).toEqual({
      ok: true,
      value: { log: ["before", "after 41"], total: 42 },
      toolCalls: [{ name: "job" }],
    })
    expect(events).toEqual(["before rec:0", "after rec:0 success"])
  })

  test("wait runs right after start and right at resume regardless of how the program uses the promise", async () => {
    const jobs = durableJobs()
    const read = idempotentManual()
    const tools = { job: jobs.tool, read: read.tool }
    // One durable call is in Promise.all with another call, one is chained with .then, and one is stored
    // unawaited in a variable and only awaited after the others settle on resume.
    const code = `
      const stored = tools.job({ value: 1 })
      const chained = tools.job({ value: 2 }).then((res) => res.value * 10)
      const [allJob, allRead] = await Promise.all([tools.job({ value: 3 }), tools.read({ value: 4 })])
      const chainedValue = await chained
      const storedValue = (await stored).value
      return [storedValue, chainedValue, allJob.value, allRead.value]`
    const run = background(CodeMode.make({ tools }).program(code, undefined, { runId: "p" }))
    await read.called()
    // All three durable calls ran start and wait before the suspend, even though `stored` has not been awaited.
    expect(jobs.log).toEqual(["start p:0", "wait p:0 p:0", "start p:1", "wait p:1 p:1", "start p:2", "wait p:2 p:2"])

    const suspended = suspendedOf(await Effect.runPromise(run.suspend))
    read.reset()
    jobs.reset()
    const resumed = background(CodeMode.make({ tools }).resume(CodeMode.toBytes(suspended.state)))
    await read.called()
    // Right at resume, the VM calls wait(data) on all three `started` calls before any of them settles.
    expect(jobs.log.slice(6)).toEqual(["wait p:0 p:0", "wait p:1 p:1", "wait p:2 p:2"])

    // Even if the unawaited `stored` job finishes first on resume, its result waits on the promise until awaited later.
    jobs.finish("p:0", 10)
    jobs.finish("p:1", 2)
    jobs.finish("p:2", 30)
    read.attempts[1]!.answer(40)
    expect(await Effect.runPromise(resumed.result)).toEqual({
      ok: true,
      value: [10, 20, 30, 40],
      toolCalls: [{ name: "job" }, { name: "job" }, { name: "job" }, { name: "read" }],
    })
  })

  test("a durable tool calls cancel(data) on a real interrupt, not on suspend", async () => {
    const jobs = durableJobs()
    const events: Array<string> = []
    const hooks: CodeMode.Hooks = {
      "tool.after": (call, result) => Effect.sync(() => void events.push(`${call.key} ${result.status}`)),
    }
    const runtime = CodeMode.make({ tools: { job: jobs.tool }, hooks })

    // 1. Background work left running when the program returns is interrupted and cancelled once.
    const leftRunning = background(
      runtime.program(`tools.job({ value: 1 }); return "left"`, undefined, { runId: "c1" }),
    )
    expect(await Effect.runPromise(leftRunning.result)).toMatchObject({ ok: true, value: "left" })
    expect(jobs.jobs.get("c1:0")!.cancelled).toBe(1)
    expect(events).toEqual(["c1:0 interrupted"])

    // 2. Interrupting the running fiber cancels the started job once.
    jobs.reset()
    const program = runtime.program(`return (await tools.job({ value: 2 })).value`, undefined, { runId: "c2" })
    const fiber = Effect.runFork(program.run())
    await jobs.waiting()
    await Effect.runPromise(Fiber.interrupt(fiber))
    expect(jobs.jobs.get("c2:0")!.cancelled).toBe(1)
    expect(events).toEqual(["c1:0 interrupted", "c2:0 interrupted"])

    // 3. Suspending does not cancel, and interrupting after resume cancels.
    jobs.reset()
    const run = background(runtime.program(`return (await tools.job({ value: 3 })).value`, undefined, { runId: "c3" }))
    await jobs.waiting()
    const suspended = suspendedOf(await Effect.runPromise(run.suspend))
    expect(jobs.jobs.get("c3:0")!.cancelled).toBe(0)

    jobs.reset()
    const resumedProgram = runtime.resume(CodeMode.toBytes(suspended.state))
    const resumedFiber = Effect.runFork(resumedProgram.run())
    await jobs.waiting()
    await Effect.runPromise(Fiber.interrupt(resumedFiber))
    expect(jobs.jobs.get("c3:0")!.cancelled).toBe(1)
  })

  test("a Promise.all combining plain, idempotent, and durable tools suspends once safe and finishes on resume", async () => {
    const slow = manual()
    const read = idempotentManual()
    const jobs = durableJobs()
    const tools = { slow: slow.tool, read: read.tool, job: jobs.tool }
    const code = `
      const [a, b, c] = await Promise.all([
        tools.slow({ value: 10 }),
        tools.read({ value: 20 }),
        tools.job({ value: 30 }),
      ])
      return [a.value, b.value, c.value]`
    const run = background(CodeMode.make({ tools }).program(code, undefined, { runId: "mix" }))
    await Promise.all([slow.called(), read.called(), jobs.waiting()])

    // While `slow` (plain) is still running, suspend is refused and lists only `tools.slow`.
    const error = await blocked(run)
    expect(error.running).toEqual([{ key: "mix:0", path: "tools.slow" }])

    // Once `slow` finishes, only `read` (idempotent) and `job` (durable in started) remain in flight.
    slow.calls[0]!.answer(10)
    await Promise.resolve()
    const suspended = suspendedOf(await Effect.runPromise(run.suspend))
    expect(read.attempts[0]!.interrupted).toBe(true)
    expect(jobs.jobs.get("mix:2")!.cancelled).toBe(0)

    read.reset()
    jobs.reset()
    const resumed = background(CodeMode.make({ tools }).resume(CodeMode.toBytes(suspended.state)))
    await Promise.all([read.called(), jobs.waiting()])
    // `slow` was not called again; `read` reran with key `mix:1`; `job` waited on data `mix:2`.
    expect(slow.calls).toHaveLength(1)
    expect(read.attempts.map((a) => a.key)).toEqual(["mix:1", "mix:1"])
    expect(jobs.log).toEqual(["start mix:2", "wait mix:2 mix:2", "wait mix:2 mix:2"])

    read.attempts[1]!.answer(20)
    jobs.finish("mix:2", 30)
    expect(await Effect.runPromise(resumed.result)).toEqual({
      ok: true,
      value: [10, 20, 30],
      toolCalls: [{ name: "slow" }, { name: "read" }, { name: "job" }],
    })
  })

  test("call keys use runId (or a generated UUID), are unique per call, and stay stable across suspend and resume", async () => {
    const read = idempotentManual()
    const seenKeys: Array<string> = []
    const echo = Tool.make({
      description: "Echoes key",
      input: Value,
      output: Schema.String,
      execute: (_, { key }) => Effect.succeed(key),
    })
    const runtime = CodeMode.make({
      tools: { read: read.tool, echo },
      hooks: {
        "tool.before": (call) => Effect.sync(() => void seenKeys.push(`hook:${call.name}:${call.key}`)),
      },
    })
    const code = `
      const k0 = await tools.echo({ value: 1 })
      const v1 = await tools.read({ value: 2 })
      const k2 = await tools.echo({ value: v1.value })
      return [k0, v1.value, k2]`
    const run = background(runtime.program(code, undefined, { runId: "custom-run" }))
    await read.called()
    const suspended = suspendedOf(await Effect.runPromise(run.suspend))
    expect(suspended.state.header.runId).toBe("custom-run")

    read.reset()
    const resumed = background(runtime.resume(CodeMode.toBytes(suspended.state)))
    await read.called()
    read.attempts[1]!.answer(42)
    expect(await Effect.runPromise(resumed.result)).toEqual({
      ok: true,
      value: ["custom-run:0", 42, "custom-run:2"],
      toolCalls: [{ name: "echo" }, { name: "read" }, { name: "echo" }],
    })
    expect(seenKeys).toEqual(["hook:echo:custom-run:0", "hook:read:custom-run:1", "hook:echo:custom-run:2"])

    // Without an explicit runId, a generated UUID prefixes every key.
    const auto = await Effect.runPromise(runtime.program(`return await tools.echo({ value: 1 })`).run())
    expect(auto).toMatchObject({ ok: true, value: expect.stringMatching(/^[0-9a-f-]{36}:0$/) })
  })

  test("Tool.idempotent and Tool.durable infer input from schema, data from start, union services across start/wait/cancel, and check output", async () => {
    class StartService extends Context.Service<StartService, { readonly prefix: string }>()("test/StartService") {}
    class WaitService extends Context.Service<WaitService, { readonly multiplier: number }>()("test/WaitService") {}
    class CancelService extends Context.Service<CancelService, { readonly onCancel: (id: string) => void }>()(
      "test/CancelService",
    ) {}

    const idempotentTyped = Tool.make({
      description: "Typed idempotent tool",
      input: Schema.Struct({ name: Schema.String }),
      output: Schema.String,
      execute: Tool.idempotent((input, { key }) => {
        const checkName: string = input.name
        // @ts-expect-error input is strictly typed from input schema, not any
        void input.nonexistent
        return Effect.succeed(`${checkName}:${key}`)
      }),
    })

    const durableTyped = Tool.make({
      description: "Typed durable tool",
      input: Schema.Struct({ name: Schema.String, count: Schema.Number }),
      output: Schema.Struct({ label: Schema.String }),
      execute: Tool.durable({
        start: (input, { key }) =>
          Effect.gen(function* () {
            const svc = yield* StartService
            const checkName: string = input.name
            // @ts-expect-error input is strictly typed from input schema, not any
            void input.nonexistent
            return { jobId: `${svc.prefix}:${checkName}:${key}`, attempts: input.count }
          }),
        wait: (data, { key }) =>
          Effect.gen(function* () {
            const svc = yield* WaitService
            const checkJobId: string = data.jobId
            const checkAttempts: number = data.attempts * svc.multiplier
            // @ts-expect-error wait receives start's exact data shape
            void data.nonexistent
            return { label: `${checkJobId}:${checkAttempts}:${key}` }
          }),
        cancel: (data) =>
          Effect.gen(function* () {
            const svc = yield* CancelService
            const checkJobId: string = data.jobId
            // @ts-expect-error cancel receives start's exact data shape
            void data.nonexistent
            svc.onCancel(checkJobId)
          }),
      }),
    })
    Tool.make({
      description: "Mismatched output",
      input: Value,
      output: Value,
      // @ts-expect-error wait output is checked against the tool's output schema
      execute: Tool.durable({
        start: () => Effect.succeed({ id: "1" }),
        wait: ({ id }) => Effect.succeed({ wrong: id }),
        cancel: () => Effect.void,
      }),
    })
    expect(idempotentTyped._tag).toBe("CodeModeTool")
    expect(durableTyped._tag).toBe("CodeModeTool")
    if (false as boolean) {
      // @ts-expect-error resolved Tool.execute is not callable without narrowing
      idempotentTyped.execute({ name: "a" }, { key: "k" })
      // @ts-expect-error resolved Tool.execute is not callable without narrowing
      durableTyped.execute({ name: "b", count: 1 }, { key: "k" })
    }

    const runtime = CodeMode.make({
      tools: { idem: idempotentTyped, dur: durableTyped },
    })
    const result = await Effect.runPromise(
      runtime
        .program(
          `return [await tools.idem({ name: "a" }), (await tools.dur({ name: "b", count: 3 })).label]`,
          undefined,
          { runId: "svc" },
        )
        .run()
        .pipe(
          Effect.provideService(StartService, { prefix: "p" }),
          Effect.provideService(WaitService, { multiplier: 10 }),
          Effect.provideService(CancelService, { onCancel: () => {} }),
        ),
    )
    expect(result).toEqual({
      ok: true,
      value: ["a:svc:0", "p:b:svc:1:30:svc:1"],
      toolCalls: [{ name: "idem" }, { name: "dur" }],
    })
  })

  test("suspending a resumed program before run() starts waits for driver.resume() and leaves nothing running", async () => {
    const read = idempotentManual()
    const runtime = CodeMode.make({ tools: { read: read.tool } })
    const initial = background(
      runtime.program(`return (await tools.read({ value: 5 })).value`, undefined, { runId: "sr" }),
    )
    await read.called()
    const firstSuspended = suspendedOf(await Effect.runPromise(initial.suspend))

    // Re-suspend the resumed program immediately from another fiber before run() begins.
    read.reset()
    const secondSuspended = suspendedOf(
      await Effect.runPromise(
        Effect.gen(function* () {
          const resumed = runtime.resume(CodeMode.toBytes(firstSuspended.state))
          const fiber = yield* Effect.forkChild(resumed.run())
          const suspended = yield* resumed.suspend()
          expect(yield* Fiber.join(fiber)).toBe(suspended)
          return suspended
        }),
      ),
    )
    // If driver.resume() launched the idempotent call, suspending detached and interrupted it.
    for (const attempt of read.attempts) expect(attempt.interrupted).toBe(true)

    read.reset()
    const finalRun = background(runtime.resume(CodeMode.toBytes(secondSuspended.state)))
    await read.called()
    read.attempts[read.attempts.length - 1]!.answer(5)
    expect(await Effect.runPromise(finalRun.result)).toEqual({
      ok: true,
      value: 5,
      toolCalls: [{ name: "read" }],
    })
  })

  test("a detached idempotent or durable call that settles at a slice before interruption does not fire tool.after twice", async () => {
    const afterEvents: Array<string> = []
    let resolveIdem!: (value: number) => void
    let idemCalled = latch()
    const idem = Tool.make({
      description: "Idempotent settling on detach",
      input: Value,
      output: Value,
      execute: Tool.idempotent((input) =>
        Effect.promise(() => {
          idemCalled.resolve()
          return new Promise<number>((r) => {
            resolveIdem = r
          }).then((v) => ({ value: v + input.value }))
        }),
      ),
    })
    const hold = holding()
    const runtime = CodeMode.make({
      tools: { idem },
      extensions: [hold.extension],
      hooks: {
        "tool.after": (call, res) => Effect.sync(() => void afterEvents.push(`${call.key}:${res.status}`)),
      },
    })
    // Run a busy loop alongside the in-flight idempotent call so suspend lands at a slice.
    const code = `
      const p = tools.idem({ value: 1 })
      while (held()) {}
      return (await p).value`
    const run = background(runtime.program(code, undefined, { runId: "sl" }))
    await Promise.all([idemCalled.promise, hold.entered()])
    // Resolve the underlying promise right as suspend detaches, so the fiber settles with success while detaching.
    const suspendPromise = Effect.runPromise(hold.suspend(run.suspend))
    resolveIdem(41)
    const suspended = suspendedOf(await suspendPromise)
    expect(afterEvents).toEqual([])

    idemCalled = latch()
    const resumed = background(runtime.resume(CodeMode.toBytes(suspended.state)))
    await idemCalled.promise
    resolveIdem(41)
    expect(await Effect.runPromise(resumed.result)).toEqual({
      ok: true,
      value: 42,
      toolCalls: [{ name: "idem" }],
    })
    expect(afterEvents).toEqual(["sl:0:success"])
  })

  test("invalid start JSON and wait failures fire tool.after with failure", async () => {
    // 1. Non-JSON data returned from start fires tool.after with failure.
    const badStartEvents: Array<string> = []
    const badStart = Tool.make({
      description: "Bad start data",
      input: Value,
      output: Value,
      execute: Tool.durable({
        start: () => {
          const circular: Record<string, unknown> = {}
          circular.self = circular
          return Effect.succeed(circular as unknown as CodeMode.DataValue)
        },
        wait: () => Effect.succeed({ value: 1 }),
        cancel: () => Effect.void,
      }),
    })
    const badOutcome = await Effect.runPromise(
      CodeMode.make({
        tools: { bad: badStart },
        hooks: {
          "tool.after": (call, res) => Effect.sync(() => void badStartEvents.push(`${call.key}:${res.status}`)),
        },
      })
        .program(`return await tools.bad({ value: 1 })`, undefined, { runId: "bad" })
        .run(),
    )
    expect(badOutcome).toMatchObject({ ok: false, error: { kind: "InvalidToolOutput" } })
    expect(badStartEvents).toEqual(["bad:0:failure"])

    // 2. A failing wait rejects the call's promise with a catchable ToolError and fires tool.after with failure.
    const waitEvents: Array<string> = []
    const failingWait = Tool.make({
      description: "Failing wait",
      input: Value,
      output: Value,
      execute: Tool.durable({
        start: (input, { key }) => Effect.succeed({ key, v: input.value }),
        wait: ({ key }) => Effect.fail(new Error(`wait boom ${key}`)),
        cancel: () => Effect.void,
      }),
    })
    const caughtWait = await Effect.runPromise(
      CodeMode.make({
        tools: { failWait: failingWait },
        hooks: {
          "tool.after": (call, res) => Effect.sync(() => void waitEvents.push(`${call.key}:${res.status}`)),
        },
      })
        .program(
          `try { return await tools.failWait({ value: 1 }) } catch (e) { return [e.name, e.message] }`,
          undefined,
          { runId: "wf" },
        )
        .run(),
    )
    expect(caughtWait).toEqual({
      ok: true,
      value: ["Error", "wait boom wf:0"],
      toolCalls: [{ name: "failWait" }],
    })
    expect(waitEvents).toEqual(["wf:0:failure"])
  })

  test("resuming a started durable call fails with SnapshotError when the tool was removed or is no longer durable, and completed calls clear their data", async () => {
    const jobs = durableJobs()
    const read = idempotentManual()
    const runtime = CodeMode.make({ tools: { job: jobs.tool, read: read.tool } })
    const run = background(
      runtime.program(
        `const first = await tools.job({ value: 1 }); const second = await tools.read({ value: 2 }); return first.value + second.value`,
        undefined,
        { runId: "chg" },
      ),
    )
    await jobs.waiting()
    const suspendedWhileStarted = suspendedOf(await Effect.runPromise(run.suspend))

    // Removing the tool or changing it to plain/idempotent refuses resume with SnapshotError.
    const plainTool = Tool.make({
      description: "Plain",
      input: Value,
      output: Value,
      execute: (input) => Effect.succeed(input),
    })
    const toolSets: ReadonlyArray<Record<string, Tool.Tool>> = [{}, { job: plainTool }, { job: read.tool }]
    for (const tools of toolSets) {
      expect((await refusal(CodeMode.make({ tools }).resume(suspendedWhileStarted.state))).message).toContain(
        "cannot resume because that function is no longer a durable function",
      )
    }

    // Complete `job` while `read` is still running: `job` moves to the inbox with its `data` cleared.
    const jobs2 = durableJobs()
    const read2 = idempotentManual()
    const jobDone = latch()
    const run2 = background(
      CodeMode.make({
        tools: { job: jobs2.tool, read: read2.tool },
        hooks: { "tool.after": (call) => Effect.sync(() => void (call.key === "chg2:0" && jobDone.resolve())) },
      }).program(
        `const [a, b] = await Promise.all([tools.job({ value: 1 }), tools.read({ value: 2 })]); return a.value + b.value`,
        undefined,
        { runId: "chg2" },
      ),
    )
    await Promise.all([jobs2.waiting(), read2.called()])
    jobs2.finish("chg2:0", 10)
    await jobDone.promise
    const suspendedAfterJob = suspendedOf(await Effect.runPromise(run2.suspend))
    expect(JSON.stringify(suspendedAfterJob.state)).not.toContain('"tags"')
    read2.reset()
    const resumedAfterJob = background(
      CodeMode.make({ tools: { job: jobs2.tool, read: read2.tool } }).resume(suspendedAfterJob.state),
    )
    await read2.called()
    read2.attempts[1]!.answer(20)
    expect(await Effect.runPromise(resumedAfterJob.result)).toEqual({
      ok: true,
      value: 30,
      toolCalls: [{ name: "job" }, { name: "read" }],
    })
  })
})

describe("idempotent and durable extension calls", () => {
  test("an idempotent extension call in flight can be suspended, is interrupted without firing after, and reruns on resume with the same key", async () => {
    const attempts: Array<{ key: string; interrupted: boolean; answer: (value: number) => void }> = []
    let called = latch()
    const read = Host.fn(
      (_args, call) =>
        Effect.callback<number>((resume) => {
          const attempt = {
            key: call.key,
            interrupted: false,
            answer: (value: number) => resume(Effect.succeed(value)),
          }
          attempts.push(attempt)
          called.resolve()
          return Effect.sync(() => void (attempt.interrupted = true))
        }),
      { type: "async", idempotent: true },
    )
    const extension = Extension.make({ name: "read", globals: { read } })
    const events: Array<string> = []
    const hooks: CodeMode.Hooks = {
      "extension.before": (call) => Effect.sync(() => void events.push(`before ${call.name} ${call.args[0]}`)),
      "extension.after": (call, result) => Effect.sync(() => void events.push(`after ${call.name} ${result.status}`)),
    }
    const run = background(
      CodeMode.make({ extensions: [extension], hooks }).program(`return (await read(41)) + 1`, undefined, {
        runId: "rx",
      }),
    )
    await called.promise
    expect(attempts).toHaveLength(1)
    expect(attempts[0]!.key).toBe("rx:0")

    const suspended = suspendedOf(await Effect.runPromise(run.suspend))
    expect(suspendedOf(await Effect.runPromise(run.result))).toBe(suspended)
    expect(attempts[0]!.interrupted).toBe(true)
    // Detaching to suspend does not fire extension.after.
    expect(events).toEqual(["before read 41"])

    called = latch()
    const resumed = background(
      CodeMode.make({ extensions: [extension], hooks }).resume(CodeMode.toBytes(suspended.state)),
    )
    await called.promise
    expect(attempts).toHaveLength(2)
    expect(attempts[1]!.key).toBe("rx:0")
    attempts[1]!.answer(41)
    expect(await Effect.runPromise(resumed.result)).toEqual({ ok: true, value: 42, toolCalls: [] })
    expect(events).toEqual(["before read 41", "after read success"])
  })

  test("an idempotent extension call fires before and after once across two suspends", async () => {
    const attempts: Array<(value: number) => void> = []
    let called = latch()
    const read = Host.fn(
      () =>
        Effect.callback<number>((resume) => {
          attempts.push((value) => resume(Effect.succeed(value)))
          called.resolve()
        }),
      { type: "async", idempotent: true },
    )
    const extension = Extension.make({ name: "read", globals: { read } })
    const events: Array<string> = []
    const hooks: CodeMode.Hooks = {
      "extension.before": (call) => Effect.sync(() => void events.push(`before ${call.name}`)),
      "extension.after": (call, result) => Effect.sync(() => void events.push(`after ${call.name} ${result.status}`)),
    }
    const runtime = () => CodeMode.make({ extensions: [extension], hooks })
    let run: ReturnType<typeof background<unknown>> = background<unknown>(
      runtime().program(`return (await read()) + 1`, undefined, { runId: "r2" }),
    )
    for (let cycle = 0; cycle < 2; cycle++) {
      await called.promise
      called = latch()
      const suspended = suspendedOf(await Effect.runPromise(run.suspend))
      run = background(runtime().resume(CodeMode.toBytes(suspended.state)))
    }
    await called.promise
    expect(attempts).toHaveLength(3)
    attempts[2]!(41)
    expect(await Effect.runPromise(run.result)).toEqual({ ok: true, value: 42, toolCalls: [] })
    expect(events).toEqual(["before read", "after read success"])
  })

  test("a suspend that interrupts an extension call's before fires it again on resume", async () => {
    let entered = latch()
    const read = Host.fn(() => Effect.succeed(41), { type: "async", idempotent: true })
    const extension = Extension.make({ name: "read", globals: { read } })
    const events: Array<string> = []
    let blocking = true
    const hooks: CodeMode.Hooks = {
      "extension.before": () =>
        Effect.suspend(() => {
          events.push("before start")
          entered.resolve()
          return blocking ? Effect.never : Effect.sync(() => void events.push("before end"))
        }),
      "extension.after": (_call, result) => Effect.sync(() => void events.push(`after ${result.status}`)),
    }
    const run = background(
      CodeMode.make({ extensions: [extension], hooks }).program(`return (await read()) + 1`, undefined, {
        runId: "rb",
      }),
    )
    await entered.promise
    const state = suspendedOf(await Effect.runPromise(run.suspend)).state
    blocking = false
    entered = latch()
    const resumed = background(CodeMode.make({ extensions: [extension], hooks }).resume(CodeMode.toBytes(state)))
    expect(await Effect.runPromise(resumed.result)).toEqual({ ok: true, value: 42, toolCalls: [] })
    expect(events).toEqual(["before start", "before start", "before end", "after success"])
  })

  /** A durable extension over an in-memory job table, with an optional gate on `start`. */
  const durableExtension = () => {
    const jobs = new Map<string, { result: ReturnType<typeof latch<number>>; cancelled: number }>()
    const log: Array<string> = []
    let started = latch()
    let waiting = latch()
    let gate: Promise<void> | undefined
    const extension = Extension.make({
      name: "jobs",
      globals: {
        job: Host.durableFn({
          start: (args, { key }) =>
            Effect.gen(function* () {
              log.push(`start ${key}`)
              jobs.set(key, { result: latch<number>(), cancelled: 0 })
              started.resolve()
              if (gate !== undefined) yield* Effect.promise(() => gate!)
              return { job: key, value: args[0] as number }
            }),
          wait: (data) =>
            Effect.promise(() => {
              log.push(`wait ${data.job}`)
              waiting.resolve()
              return jobs.get(data.job)!.result.promise.then((value) => ({ value }))
            }),
          cancel: ({ job }) =>
            Effect.sync(() => {
              log.push(`cancel ${job}`)
              jobs.get(job)!.cancelled += 1
            }),
        }),
      },
    })
    return {
      extension,
      jobs,
      log,
      gate: (promise: Promise<void>) => (gate = promise),
      started: () => started.promise,
      waiting: () => waiting.promise,
      finish: (key: string, value: number) => jobs.get(key)!.result.resolve(value),
      // A fresh runtime starts new waits; the log and jobs outlive it.
      reset: () => {
        started = latch()
        waiting = latch()
        gate = undefined
      },
    }
  }

  test("a durable extension call blocks suspend while starting, then suspends while waiting and reconnects on resume", async () => {
    const jobs = durableExtension()
    const held = latch()
    jobs.gate(held.promise)
    const events: Array<string> = []
    const hooks: CodeMode.Hooks = {
      "extension.before": (call) => Effect.sync(() => void events.push(`before ${call.name} ${call.args[0]}`)),
      "extension.after": (call, result) =>
        Effect.sync(() => void events.push(`after ${call.name} ${call.args[0]} ${result.status}`)),
    }
    const run = background(
      CodeMode.make({ extensions: [jobs.extension], hooks }).program(`return (await job(21)).value`, undefined, {
        runId: "dx",
      }),
    )
    await jobs.started()
    expect((await blocked(run)).running).toEqual([{ key: "dx:0", path: "job" }])
    held.resolve()
    await jobs.waiting()
    expect(jobs.log).toEqual(["start dx:0", "wait dx:0"])
    expect(events).toEqual(["before job 21"])

    const suspended = suspendedOf(await Effect.runPromise(run.suspend))
    // Suspend detaches the wait: no cancel, and no after until the resumed wait ends.
    expect(jobs.log).toEqual(["start dx:0", "wait dx:0"])
    expect(jobs.jobs.get("dx:0")!.cancelled).toBe(0)
    expect(events).toEqual(["before job 21"])

    jobs.reset()
    const resumed = background(
      CodeMode.make({ extensions: [jobs.extension], hooks }).resume(CodeMode.toBytes(suspended.state)),
    )
    await jobs.waiting()
    expect(jobs.log).toEqual(["start dx:0", "wait dx:0", "wait dx:0"])
    // before fires on start only, not again when the wait reconnects.
    expect(events).toEqual(["before job 21"])
    jobs.finish("dx:0", 21)
    expect(await Effect.runPromise(resumed.result)).toEqual({ ok: true, value: 21, toolCalls: [] })
    // The resumed wait rebuilds the call's arguments for its after hook.
    expect(events).toEqual(["before job 21", "after job 21 success"])
  })

  test("a durable extension call runs cancel and reports interrupted on a real abort, never on suspend", async () => {
    const jobs = durableExtension()
    const events: Array<string> = []
    const hooks: CodeMode.Hooks = {
      "extension.before": (call) => Effect.sync(() => void events.push(`before ${call.name} ${call.args[0]}`)),
      "extension.after": (call, result) =>
        Effect.sync(() => void events.push(`after ${call.name} ${call.args[0]} ${result.status}`)),
    }
    const program = CodeMode.make({ extensions: [jobs.extension], hooks }).program(
      `return (await job(7)).value`,
      undefined,
      { runId: "dc" },
    )
    const fiber = Effect.runFork(program.run())
    await jobs.waiting()
    const suspended = suspendedOf(await Effect.runPromise(program.suspend()))
    expect(await Effect.runPromise(Fiber.join(fiber))).toMatchObject({ ok: "suspended" })
    expect(jobs.jobs.get("dc:0")!.cancelled).toBe(0)
    expect(events).toEqual(["before job 7"])

    jobs.reset()
    const resumed = CodeMode.make({ extensions: [jobs.extension], hooks }).resume(CodeMode.toBytes(suspended.state))
    const resumedFiber = Effect.runFork(resumed.run())
    await jobs.waiting()
    await Effect.runPromise(Fiber.interrupt(resumedFiber))
    expect(jobs.jobs.get("dc:0")!.cancelled).toBe(1)
    expect(jobs.log).toEqual(["start dc:0", "wait dc:0", "wait dc:0", "cancel dc:0"])
    // The wait's interruption ends the call, so cancel does not report it a second time.
    expect(events).toEqual(["before job 7", "after job 7 interrupted"])
  })
})

describe("per-function snapshot hooks", () => {
  type Saved = {
    readonly url: string
    readonly status: number
    readonly headers: ReadonlyArray<readonly [string, string]>
    readonly body: Uint8Array
  }
  const savedSymbol = Symbol("saved")

  /** A fetch-like extension whose resolved responses save and restore their methods through `Host.fn` hooks. */
  const web = (snapshot: Partial<Host.Snapshot> = {}) => {
    const counts = { encode: 0, decode: 0 }
    const makeResponse = (saved: Saved) => {
      const headers = Object.fromEntries(saved.headers)
      const text = () => new TextDecoder().decode(saved.body)
      return {
        [savedSymbol]: saved,
        url: saved.url,
        status: saved.status,
        ok: saved.status >= 200 && saved.status <= 299,
        headers: {
          get: (name: string) => headers[name.toLowerCase()] ?? null,
          has: (name: string) => name.toLowerCase() in headers,
        },
        text: async () => text(),
        json: async () => JSON.parse(text()) as unknown,
        bytes: async () => saved.body,
      }
    }
    const extension = Extension.make({
      name: "fetch",
      globals: {
        fetch: Host.fn(
          (args) =>
            makeResponse({
              url: args[0] as string,
              status: 200,
              headers: [["x-id", "7"]],
              body: new TextEncoder().encode(JSON.stringify({ url: args[0], ok: true })),
            }),
          {
            type: "async",
            snapshot: {
              encode: (value) => (counts.encode++, (value as { readonly [savedSymbol]: Saved })[savedSymbol]),
              decode: (data) => (counts.decode++, makeResponse(data as Saved)),
              ...snapshot,
            },
          },
        ),
      },
    })
    return { extension, counts }
  }

  const code = `
    const res = await fetch("https://a.test/")
    const text = res.text
    const header = res.headers.get
    await tools.job({ value: 1 })
    return [await text(), await res.json(), header("x-id"), res.headers.has("x-id"), [...(await res.bytes())].length, res.url, res.ok]`

  const suspendWith = async (extension: Extension.Extension) => {
    const jobs = durableJobs()
    const run = background(
      CodeMode.make({ tools: { job: jobs.tool }, extensions: [extension] }).program(code, undefined, {
        runId: "h",
      }),
    )
    await jobs.waiting()
    return { jobs, run }
  }

  test("methods on an extension-returned response survive suspend and resume in a fresh runtime", async () => {
    const { extension, counts } = web()
    const { jobs, run } = await suspendWith(extension)
    const encodedBefore = counts.encode
    const suspended = suspendedOf(await Effect.runPromise(run.suspend))
    expect(suspended.state.records.filter((record) => record.t === "HostValue")).toHaveLength(1)
    expect(counts.encode - encodedBefore).toBe(1)

    jobs.reset()
    const fresh = web()
    const resumed = background(
      CodeMode.make({ tools: { job: jobs.tool }, extensions: [fresh.extension] }).resume(
        CodeMode.toBytes(suspended.state),
      ),
    )
    await jobs.waiting()
    expect(fresh.counts).toEqual({ encode: 0, decode: 1 })
    jobs.finish("h:1", 1)
    const outcome = await Effect.runPromise(resumed.result)
    expect(outcome).toEqual({
      ok: true,
      value: [
        '{"url":"https://a.test/","ok":true}',
        { url: "https://a.test/", ok: true },
        "7",
        true,
        35,
        "https://a.test/",
        true,
      ],
      toolCalls: [{ name: "job" }],
    })
  })

  test("a restored function passed back to the host arrives as the restored host function", async () => {
    const files = () => {
      const texts = new WeakSet<Function>()
      const makeFile = (name: string) => {
        const text = () => name
        texts.add(text)
        return { name, text }
      }
      return Extension.make({
        name: "files",
        globals: {
          file: Host.fn((args) => makeFile(args[0] as string), {
            snapshot: {
              encode: (value) => ({ name: (value as { readonly name: string }).name }),
              decode: (data) => makeFile((data as { readonly name: string }).name),
            },
          }),
          known: Host.fn((args) => texts.has(args[0] as Function), { takesFunctions: true }),
        },
      })
    }
    const jobs = durableJobs()
    const run = background(
      CodeMode.make({ tools: { job: jobs.tool }, extensions: [files()] }).program(
        `const f = file("a"); await tools.job({ value: 1 }); return known(f.text)`,
        undefined,
        { runId: "h" },
      ),
    )
    await jobs.waiting()
    const suspended = suspendedOf(await Effect.runPromise(run.suspend))
    jobs.reset()
    const resumed = background(
      CodeMode.make({ tools: { job: jobs.tool }, extensions: [files()] }).resume(CodeMode.toBytes(suspended.state)),
    )
    await jobs.waiting()
    jobs.finish("h:1", 1)
    expect(await Effect.runPromise(resumed.result)).toMatchObject({ ok: true, value: true })
  })

  test("a suspend fails, and the run goes on, when encode throws or returns non-plain data", async () => {
    const cases: ReadonlyArray<readonly [Partial<Host.Snapshot>, string]> = [
      [
        { encode: () => undefined },
        "The run's state couldn't be saved: The host function fetch saved a value it returned as data holding undefined; snapshot.encode must give plain data (JSON values and Uint8Arrays).",
      ],
      [
        { encode: () => ({ when: new Date(0) }) },
        "The run's state couldn't be saved: The host function fetch saved a value it returned as data holding a Date; snapshot.encode must give plain data (JSON values and Uint8Arrays).",
      ],
      [
        { encode: () => ({ run: () => 1 }) },
        "The run's state couldn't be saved: The host function fetch saved a value it returned as data holding a function; snapshot.encode must give plain data (JSON values and Uint8Arrays).",
      ],
      [
        {
          encode: () => {
            throw new Error("no")
          },
        },
        "The run's state couldn't be saved: The host function fetch couldn't save a value it returned: no",
      ],
    ]
    for (const [snapshot, message] of cases) {
      const { jobs, run } = await suspendWith(web(snapshot).extension)
      const error = await blocked(run)
      expect(error.message).toBe(message)
      expect(error.running).toEqual([])
      jobs.finish("h:1", 1)
      expect(await Effect.runPromise(run.result)).toMatchObject({
        ok: true,
        value: [
          '{"url":"https://a.test/","ok":true}',
          { url: "https://a.test/", ok: true },
          "7",
          true,
          35,
          "https://a.test/",
          true,
        ],
      })
    }
  })

  test("a Buffer or Uint8Array view returned by snapshot.encode copies only its slice, not the underlying slab", async () => {
    const slab = new ArrayBuffer(8192)
    const view = new Uint8Array(slab, 100, 4)
    view.set(new TextEncoder().encode('"hi"'))
    const { extension } = web({
      encode: (value) => ({
        ...(value as { readonly [savedSymbol]: Saved })[savedSymbol],
        body: Buffer.from(view.buffer, view.byteOffset, view.byteLength),
      }),
    })
    const { jobs, run } = await suspendWith(extension)
    const suspended = suspendedOf(await Effect.runPromise(run.suspend))
    // The serialized ArrayBuffer record holds only the 4-byte slice, not the 8 KiB slab.
    expect(suspended.state.records.filter((r) => r.t === "ArrayBuffer")).toEqual([
      { t: "ArrayBuffer", d: btoa('"hi"') },
    ])
    const fresh = web()
    const resumed = background(
      CodeMode.make({ tools: { job: jobs.tool }, extensions: [fresh.extension] }).resume(
        CodeMode.toBytes(suspended.state),
      ),
    )
    await jobs.waiting()
    jobs.finish("h:1", 1)
    expect(await Effect.runPromise(resumed.result)).toEqual({
      ok: true,
      value: ['"hi"', "hi", "7", true, 4, "https://a.test/", true],
      toolCalls: [{ name: "job" }],
    })
  })

  test("a state that holds a hooked value is refused without that extension's globals or without its hooks", async () => {
    const { extension } = web()
    const { jobs, run } = await suspendWith(extension)
    const suspended = suspendedOf(await Effect.runPromise(run.suspend))
    const unhooked = Extension.make({
      name: "fetch",
      globals: { fetch: Host.fn((args) => ({ url: args[0] }), { type: "async" }) },
    })
    for (const extensions of [[], [unhooked]]) {
      expect(
        (await refusal(CodeMode.make({ tools: { job: jobs.tool }, extensions }).resume(suspended.state))).message,
      ).toBe("This state was saved by a runtime with other host globals; resume it with the same ones.")
    }
  })
})
