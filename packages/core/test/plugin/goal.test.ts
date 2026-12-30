import { describe, expect } from "bun:test"
import { Deferred, Effect, Layer, Option, Schedule, Schema, Stream } from "effect"
import { TestClock } from "effect/testing"
import { AIError, type TextRequest, Message } from "@opencode/ai/effect"
import { Bus } from "@opencode/core/bus"
import { Database } from "@opencode/core/database/database"
import { ChatCompletions } from "@opencode/ai/apis"
import { TestLLM } from "../../../ai/test/lib/testing"
import { Agent } from "@opencode/core/agent"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNodePlatform } from "@opencode/core/effect/app-node-platform"
import { Watcher } from "@opencode/core/filesystem/watcher"
import { Job } from "@opencode/core/job"
import { KV } from "@opencode/core/kv"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Model } from "@opencode/core/model"
import { GoalPlugin } from "@opencode/core/plugin/goal"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { PluginHost } from "@opencode/core/plugin/host"
import { Provider } from "@opencode/core/provider"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionEvent } from "@opencode/schema/session-event"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { ExecutionPlane } from "@opencode/core/session/execution-plane"
import { SessionStore } from "@opencode/core/session/store"
import { ExecutionProcessTable, SessionTable } from "@opencode/core/session/sql"
import { eq } from "drizzle-orm"
import { Goal } from "@opencode/schema/goal"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { tempGlobalLayer } from "../fixture/global"
import { offlineModels } from "../fixture/models"
import { tmpdirScoped } from "../fixture/tmpdir"
import { testEffect } from "../lib/effect"
import { languageModel } from "../../../ai/test/lib/model"

const llmLayer = TestLLM.layer({ fallback: TestLLM.text("Working on it", "work") })
const it = testEffect(
  Layer.merge(
    llmLayer,
    AppNodeBuilder.build(
      LayerNode.group([
        Database.node,
        Session.node,
        SessionStore.node,
        LocationServiceMap.node,
        Job.node,
        KV.node,
        Bus.node,
      ]),
      [
        Global.node.replace(tempGlobalLayer),
        offlineModels,
        Watcher.node.replace(Watcher.configured({ enabled: false })),
        LayerNodePlatform.aiClient.replace(llmLayer),
        SessionRunnerModel.node.replace(
          Layer.succeed(SessionRunnerModel.Service, {
            select: (session) => Effect.fail(new SessionRunnerModel.ModelNotSelectedError({ sessionID: session.id })),
            resolve: (session) =>
              Effect.succeed(
                SessionRunnerModel.resolved(
                  languageModel({
                    id: session.model?.id ?? "goal",
                    provider: "test",
                    api: ChatCompletions.with({ baseURL: "https://api.openai.com/v1", metadataKey: "openai" }),
                  }),
                  {
                    capabilities: { tools: true, input: ["text"], output: ["text"] },
                    cost: [],
                    limit: { context: 200_000, output: 32_000 },
                  },
                ),
              ),
          }),
        ),
      ],
    ),
  ),
)

const model = Model.Ref.make({ id: Model.ID.make("goal"), providerID: Provider.ID.make("test") })

describe("goal plugin", () => {
  it.live("keeps working in one execution until the reviewer finds the goal met", () =>
    Effect.gen(function* () {
      const session = yield* project()
      const sessions = yield* Session.Service
      const verdicts = reviewer(
        '{"verdict":"continue","reason":"The parser test still fails.","next_step":"Fix the date parser."}',
        '```json\n{"verdict":"done","reason":"All 12 tests pass."}\n```',
      )
      yield* serve(verdicts.respond)

      yield* sessions.command({ sessionID: session.id, command: "goal", text: "  Make the test suite pass  " })
      yield* sessions.wait(session.id)

      expect(verdicts.asked()).toBe(2)
      expect(yield* goal(session.id)).toMatchObject({
        objective: "Make the test suite pass",
        status: "complete",
        reason: "All 12 tests pass.",
        rounds: 1,
      })
      const messages = yield* sessions.messages({ sessionID: session.id, order: "asc" })
      // The kickoff is a notice, so timelines show the objective rather than the whole template.
      expect(messages.filter((message) => message.type === "user")).toEqual([])
      const notices = messages.filter((message) => message.type === "synthetic")
      expect(notices).toMatchObject([
        { metadata: { source: "goal", goalID: expect.any(String) } },
        { metadata: { source: "goal", goalID: expect.any(String) } },
      ])
      // Only the kickoff has a description, so timelines show it and hide the continuation.
      expect(notices.map((message) => message.type === "synthetic" && message.description)).toEqual([
        "Goal: Make the test suite pass",
        undefined,
      ])
      expect(notices[0]?.type === "synthetic" && notices[0].text).toContain(
        "<untrusted_objective>\nMake the test suite pass\n</untrusted_objective>",
      )
      expect(notices[1]?.type === "synthetic" && notices[1].text).toContain(
        "The parser test still fails.\nNext step: Fix the date parser.",
      )
      // Continuations run inside the same execution, so the Session went idle once.
      expect(messages.filter((message) => message.type === "idle")).toMatchObject([{ outcome: "succeeded" }])
    }),
  )

  for (const scenario of [
    {
      // The first round with this reason made progress; the three repeats after it did not.
      name: "the reviewer keeps giving the same reason, even with tool calls",
      tools: true,
      reasons: Array<string>(4).fill("The flaky test still fails."),
    },
    {
      name: "rounds keep passing without tool calls",
      tools: false,
      reasons: ["Two tests fail.", "One test fails.", "The lint step fails."],
    },
  ])
    it.live(`pauses when ${scenario.name}`, () =>
      Effect.gen(function* () {
        const session = yield* project()
        const sessions = yield* Session.Service
        const verdicts = reviewer(
          ...scenario.reasons.map((reason) => JSON.stringify({ verdict: "continue", reason })),
          '{"verdict":"done","reason":"Unreachable."}',
        )
        yield* serve(scenario.tools ? withTools(verdicts) : verdicts.respond)

        yield* sessions.command({ sessionID: session.id, command: "goal", text: "Fix the flaky test" })
        yield* sessions.wait(session.id)

        // The third stalled round in a row pauses instead of sending another continuation.
        expect(verdicts.asked()).toBe(scenario.reasons.length)
        expect(yield* goal(session.id)).toMatchObject({
          status: "paused",
          reason: `Not making progress: ${scenario.reasons.at(-1)}`,
          rounds: scenario.reasons.length - 1,
        })
      }),
    )

  it.live("keeps going while each round calls tools and finds a new reason", () =>
    Effect.gen(function* () {
      const session = yield* project()
      const sessions = yield* Session.Service
      const verdicts = reviewer(
        '{"verdict":"continue","reason":"Two tests fail."}',
        '{"verdict":"continue","reason":"One test fails."}',
        '{"verdict":"continue","reason":"The lint step fails."}',
        '{"verdict":"done","reason":"Everything passes."}',
      )
      yield* serve(withTools(verdicts))

      yield* sessions.command({ sessionID: session.id, command: "goal", text: "Make CI green" })
      yield* sessions.wait(session.id)

      expect(verdicts.asked()).toBe(4)
      expect(yield* goal(session.id)).toMatchObject({ status: "complete", rounds: 3, stalls: 0 })
    }),
  )

  it.live("rejects a pause with no user input in the goal round", () =>
    Effect.gen(function* () {
      const session = yield* project()
      const sessions = yield* Session.Service
      const llm = yield* TestLLM.Test
      const verdicts = reviewer(
        '{"verdict":"paused","reason":"The user asked me to stop and review."}',
        '{"verdict":"continue","reason":"Five files remain."}',
        '{"verdict":"done","reason":"All six files counted."}',
      )
      yield* serve(verdicts.respond)
      yield* sessions.prompt({ sessionID: session.id, text: "Stop the previous task" })
      yield* sessions.wait(session.id)

      // An attachment makes the kickoff a stored user message, still generated by the goal plugin.
      yield* sessions.command({
        sessionID: session.id,
        command: "goal",
        text: "Count six files",
        files: [{ uri: "data:text/plain;base64,ZjEudHh0", name: "files.txt" }],
      })
      yield* sessions.wait(session.id)

      expect(yield* goal(session.id)).toMatchObject({ status: "complete", rounds: 1 })
      const reviews = (yield* llm.requests()).filter(isReview)
      expect(reviews).toHaveLength(3)
      for (const review of reviews) {
        const prompt = Message.text(review.messages.at(-1)!)
        expect(prompt).not.toContain('"paused"')
        expect(prompt).not.toContain("Stop acting as the assistant")
        expect(prompt).not.toContain("Stop the previous task")
      }
    }),
  )

  it.live("pauses when the reviewer gives no usable verdict twice", () =>
    Effect.gen(function* () {
      const session = yield* project()
      const sessions = yield* Session.Service
      const verdicts = reviewer("Looks good to me.", "I think so.")
      yield* serve(verdicts.respond)

      yield* sessions.command({ sessionID: session.id, command: "goal", text: "Ship it" })
      yield* sessions.wait(session.id)

      expect(verdicts.asked()).toBe(2)
      expect(yield* goal(session.id)).toMatchObject({
        status: "paused",
        reason: "The goal reviewer gave no usable verdict",
      })
    }),
  )

  it.live("waits for a background subagent instead of judging", () =>
    Effect.gen(function* () {
      const session = yield* project()
      const sessions = yield* Session.Service
      const jobs = yield* Job.Service
      const child = yield* sessions.create({ parentID: session.id, title: "Explore", agent: Agent.ID.make("build") })
      const done = yield* Deferred.make<string>()
      yield* jobs.start({
        id: child.id,
        type: "subagent",
        recovery: {
          kind: "subagent",
          parentSessionID: session.id,
          childSessionID: child.id,
          agent: "explore",
          description: "Explore",
        },
        run: Deferred.await(done),
      })
      yield* jobs.background(child.id)
      const verdicts = reviewer('{"verdict":"done","reason":"The report is written."}')
      yield* serve(verdicts.respond)

      yield* sessions.command({ sessionID: session.id, command: "goal", text: "Write the report" })
      yield* sessions.wait(session.id)
      expect(verdicts.asked()).toBe(0)
      expect(yield* goal(session.id)).toMatchObject({ status: "active", rounds: 0 })

      // The subagent's notice wakes the Session, and the reviewer runs once nothing is outstanding.
      yield* Deferred.succeed(done, "Found everything")
      yield* jobs.wait({ id: child.id })
      yield* sessions.synthetic({ sessionID: session.id, text: "Subagent finished" })
      yield* sessions.wait(session.id)
      expect(verdicts.asked()).toBe(1)
      expect(yield* goal(session.id)).toMatchObject({ status: "complete" })
    }),
  )

  it.live("does not wait on work a descendant owns, since only the descendant is woken", () =>
    Effect.gen(function* () {
      const session = yield* project()
      const sessions = yield* Session.Service
      const jobs = yield* Job.Service
      const child = yield* sessions.create({ parentID: session.id, title: "Explore", agent: Agent.ID.make("build") })
      const grandchild = yield* sessions.create({ parentID: child.id, title: "Dig", agent: Agent.ID.make("build") })
      yield* jobs.start({
        id: grandchild.id,
        type: "subagent",
        recovery: {
          kind: "subagent",
          parentSessionID: child.id,
          childSessionID: grandchild.id,
          agent: "explore",
          description: "Dig",
        },
        run: Effect.never,
      })
      yield* jobs.background(grandchild.id)
      yield* jobs.start({
        id: "child-shell",
        type: "shell",
        recovery: { kind: "shell", sessionID: child.id, shellID: "child-shell", command: "bun run build" },
        run: Effect.never,
      })
      yield* jobs.background("child-shell")
      const prompts: string[] = []
      const verdicts = reviewer(
        '{"verdict":"wait","reason":"bun run build is still running."}',
        '{"verdict":"done","reason":"The report is written."}',
      )
      yield* serve((request) => {
        if (isReview(request)) prompts.push(JSON.stringify(request.messages.at(-1)))
        return verdicts.respond(request)
      })

      yield* sessions.command({ sessionID: session.id, command: "goal", text: "Write the report" })
      yield* sessions.wait(session.id)

      // The grandchild reports to the child, so the reviewer runs. With none of the Session's own shells running,
      // "wait" is not offered and counts as an unusable answer.
      expect(verdicts.asked()).toBe(2)
      expect(prompts[0]).toContain("No background shells are running.")
      expect(yield* goal(session.id)).toMatchObject({ status: "complete", reason: "The report is written." })
    }),
  )

  it.live("drops the reviewer's verdict when the goal is paused while it runs", () =>
    Effect.gen(function* () {
      const session = yield* project()
      const sessions = yield* Session.Service
      const release = yield* holdReview(session.id, "continue")
      yield* sessions.command({ sessionID: session.id, command: "goal", text: "pause" })
      yield* release
      yield* sessions.wait(session.id)

      expect(yield* goal(session.id)).toMatchObject({ status: "paused", reason: "Paused by the user", rounds: 0 })
      expect(
        (yield* sessions.messages({ sessionID: session.id, order: "asc" })).flatMap((message) =>
          message.type === "synthetic" ? [message.description] : [],
        ),
      ).toEqual(["Goal: Rename the module"])
    }),
  )

  for (const result of ["done", "overflow"] as const) {
    it.live(`drops a stale ${result} after pause and queued resume, even when the resume is cancelled`, () =>
      Effect.gen(function* () {
        const session = yield* project()
        const sessions = yield* Session.Service
        const sessionID = session.id
        const release = yield* holdReview(sessionID, result)
        const original = yield* goal(sessionID)
        yield* sessions.command({ sessionID, command: "goal", text: "pause" })
        yield* sessions.command({ sessionID, command: "goal", text: "resume", delivery: "queue" })
        const inbox = yield* sessions.inbox(sessionID)
        expect(inbox).toMatchObject([{ type: "synthetic", delivery: "queue" }])
        // With the inbox empty, only the goal revision can invalidate the old verdict.
        yield* sessions.cancelInbox({ sessionID, inboxID: inbox[0]!.id })
        yield* release
        yield* sessions.wait(sessionID)
        expect(yield* goal(sessionID)).toMatchObject({ id: original!.id, status: "active", rounds: 1 })
        expect((yield* sessions.context(sessionID)).some((message) => message.type === "compaction")).toBe(false)
      }),
    )
  }

  it.live("reviews again when the user steers during a review", () =>
    Effect.gen(function* () {
      const session = yield* project()
      const sessions = yield* Session.Service
      const release = yield* holdReview(session.id, "done")
      const verdicts = reviewer('{"verdict":"paused","reason":"Stop requested."}')
      yield* serve(verdicts.respond)
      yield* sessions.prompt({ sessionID: session.id, text: "stop" })
      yield* release
      yield* sessions.wait(session.id)
      expect(verdicts.asked()).toBe(1)
      expect(yield* goal(session.id)).toMatchObject({ status: "paused", reason: "Stop requested." })
    }),
  )

  it.live("does not activate a goal when its attachment fails to materialize", () =>
    Effect.gen(function* () {
      const session = yield* project()
      const sessions = yield* Session.Service
      const verdicts = reviewer()
      yield* serve(verdicts.respond)
      const result = yield* sessions
        .command({
          sessionID: session.id,
          command: "goal",
          text: "Read the report",
          files: [{ uri: "data:invalid", name: "report" }],
        })
        .pipe(Effect.exit)
      expect(result._tag).toBe("Failure")
      expect(yield* goal(session.id)).toBeUndefined()
      yield* sessions.prompt({ sessionID: session.id, text: "Unrelated work" })
      yield* sessions.wait(session.id)
      expect(verdicts.asked()).toBe(0)
    }),
  )

  it.live("preserves an attached goal when admitting it commits a staged revert", () =>
    Effect.gen(function* () {
      const session = yield* project()
      const sessions = yield* Session.Service
      const old = yield* sessions.prompt({ sessionID: session.id, text: "Discard this" })
      yield* sessions.wait(session.id)
      yield* sessions.revert.stage({ sessionID: session.id, messageID: old.id, files: false })
      const current = yield* startGoal(session.id, true)
      expect((yield* sessions.get(session.id)).revert).toBeUndefined()
      expect((yield* sessions.context(session.id)).filter((message) => message.type === "user")).toMatchObject([
        { metadata: { goalID: current.id }, files: [{ name: "ci.txt" }] },
      ])
      yield* serve(reviewer('{"verdict":"done","reason":"CI passed."}').respond)
      yield* sessions.prompt({ sessionID: session.id, text: "Check results" })
      yield* sessions.wait(session.id)
      expect(yield* goal(session.id)).toMatchObject({ id: current.id, status: "complete", reason: "CI passed." })
    }),
  )

  it.live("does not remind or review a delivered goal from a previous server after compaction", () =>
    Effect.gen(function* () {
      const session = yield* project()
      const sessions = yield* Session.Service
      const active = yield* startGoal(session.id)
      const llm = yield* TestLLM.Test
      yield* llm.push(TestLLM.text("## Objective\n- Make CI green", "summary"))
      yield* sessions.compact({ sessionID: session.id })
      yield* sessions.wait(session.id)
      expect((yield* sessions.context(session.id))[0]).toMatchObject({ type: "compaction", status: "completed" })
      yield* setGoal(session.id, { ...active, boot: "an-earlier-process" })
      const verdicts = reviewer()
      yield* serve(verdicts.respond)
      yield* sessions.prompt({ sessionID: session.id, text: "Carry on" })
      yield* sessions.wait(session.id)
      expect(yield* reminders(session.id)).toEqual([])
      expect(verdicts.asked()).toBe(0)
      expect(yield* goal(session.id)).toMatchObject({ status: "paused" })
    }),
  )

  for (const scenario of ["retained", "omitted", "incompatible"] as const) {
    it.live(`checks the replayed objective after native compaction: ${scenario}`, () =>
      Effect.gen(function* () {
        const session = yield* project()
        const sessions = yield* Session.Service
        const llm = yield* TestLLM.Test
        yield* startGoal(session.id, true)
        const kickoff = (yield* sessions.context(session.id)).find((message) => message.type === "user")
        if (!kickoff) throw new Error("Missing attached kickoff")
        const locations = yield* LocationServiceMap.Service
        const hooks = yield* PluginHooks.Service.pipe(Effect.provide(locations.get(session.location)))
        yield* hooks.register("session", "compaction", (event) =>
          Effect.sync(() => {
            event.result = {
              summary: scenario === "omitted" ? kickoff.text : "Ignored summary",
              metadata: { recent: scenario === "omitted" ? kickoff.text : "" },
              native: { messages: [Message.user(scenario === "retained" ? kickoff.text : "Native replacement")] },
            }
          }),
        )
        yield* sessions.compact({ sessionID: session.id })
        yield* sessions.wait(session.id)
        expect((yield* sessions.context(session.id))[0]).toMatchObject({
          type: "compaction",
          status: "completed",
          native: { messages: expect.any(Array) },
        })
        if (scenario === "incompatible")
          yield* sessions.switchModel({
            sessionID: session.id,
            model: Model.Ref.make({ ...model, id: Model.ID.make("other") }),
          })
        yield* serve(reviewer().respond)
        const before = (yield* llm.requests()).length
        yield* sessions.prompt({ sessionID: session.id, text: "Carry on" })
        yield* sessions.wait(session.id)
        const next = (yield* llm.requests())[before]!
        expect(next.messages.filter((message) => Message.text(message).includes("<untrusted_objective>"))).toHaveLength(
          1,
        )
        expect(yield* reminders(session.id)).toHaveLength(scenario === "omitted" ? 1 : 0)
      }),
    )
  }

  it.live("records a single hidden goal reminder before the first prompt after compaction", () =>
    Effect.gen(function* () {
      const session = yield* project()
      const sessions = yield* Session.Service
      const llm = yield* TestLLM.Test
      const summarize = (request: TextRequest) => JSON.stringify(request.messages.at(-1)).includes("summar")
      yield* serve((request) =>
        summarize(request) ? TestLLM.text("## Objective\n- Make CI green", "summary") : TestLLM.text("On it.", "work"),
      )
      const active = yield* startGoal(session.id)

      yield* sessions.compact({ sessionID: session.id })
      yield* sessions.wait(session.id)

      const before = (yield* llm.requests()).length
      yield* sessions.prompt({ sessionID: session.id, text: "Carry on" })
      yield* sessions.wait(session.id)
      const next = (yield* llm.requests()).slice(before).find((request) => !summarize(request) && !isReview(request))
      expect(JSON.stringify(next?.messages)).toContain("A goal is active for this session. Keep working toward it.")
      // The reminder goes before the user's prompt as a hidden durable synthetic message so every request shares the prefix.
      expect(JSON.stringify(next?.messages.at(-1))).toContain("Carry on")
      const recorded = yield* reminders(session.id)
      expect(recorded).toMatchObject([{ metadata: { source: "goal", goalID: active.id, reminder: true } }])
      expect(recorded.map((message) => message.type === "synthetic" && message.description)).toEqual([undefined])
    }),
  )

  it.live("keeps the reminder in place after a compaction so each step extends the request before it", () =>
    Effect.gen(function* () {
      const session = yield* project()
      const sessions = yield* Session.Service
      const llm = yield* TestLLM.Test
      const summarize = (request: TextRequest) => JSON.stringify(request.messages.at(-1)).includes("summar")
      const calls = { remaining: 0 }
      yield* serve((request) => {
        if (summarize(request)) return TestLLM.text("## Objective\n- Make CI green", "summary")
        if (isReview(request)) return TestLLM.text('{"verdict":"paused","reason":"Stop here."}', "review")
        if (calls.remaining === 0) return TestLLM.text("On it.", "work")
        calls.remaining--
        return TestLLM.toolCall(`call-${calls.remaining}`, "missing_tool", {})
      })
      yield* startGoal(session.id)
      yield* sessions.compact({ sessionID: session.id })
      yield* sessions.wait(session.id)

      const before = (yield* llm.requests()).length
      calls.remaining = 3
      yield* sessions.prompt({ sessionID: session.id, text: "Carry on" })
      yield* sessions.wait(session.id)
      const steps = (yield* llm.requests())
        .slice(before)
        .filter((request) => !summarize(request) && !isReview(request))
        .map((request) => request.messages.map((message) => JSON.stringify([message.role, message.content])))

      expect(steps).toHaveLength(4)
      // The provider caches each request up to its last message, which the next step can only reuse as its prefix.
      steps
        .slice(1)
        .forEach((messages, index) => expect(messages.slice(0, steps[index]!.length)).toEqual(steps[index]!))
      steps.forEach((messages) =>
        expect(messages.filter((message) => message.includes("Keep working toward it."))).toHaveLength(1),
      )
    }),
  )

  it.live("keeps the post-compaction prefix across steps, review, continuation, and follow-up", () =>
    Effect.gen(function* () {
      const session = yield* project()
      const sessions = yield* Session.Service
      const llm = yield* TestLLM.Test
      const summarize = (request: TextRequest) => JSON.stringify(request.messages.at(-1)).includes("summar")
      const gate = yield* llm.gate()
      const verdicts = reviewer(
        '{"verdict":"continue","reason":"One check left.","next_step":"Run the final check."}',
        '{"verdict":"done","reason":"All checks pass."}',
      )
      // Trigger automatic overflow compaction after a large reply so the kickoff drops out of recent context.
      yield* llm.push(
        TestLLM.text("Checking. ".repeat(12_000), "work-0"),
        overflow(),
        TestLLM.text("## Objective\n- Make CI green", "summary"),
        TestLLM.toolCall("call-1", "missing_tool", {}),
        TestLLM.text("Done step 1.", "work-1"),
      )
      yield* serve((request) => {
        if (summarize(request)) return TestLLM.text("## Objective\n- Make CI green", "summary")
        if (isReview(request)) return verdicts.respond(request)
        const last = JSON.stringify(request.messages.at(-1))
        if (last.includes("One check left.")) return TestLLM.toolCall("call-2", "missing_tool", {})
        if (last.includes("Summarize what happened")) return TestLLM.text("All good.", "follow-up")
        return TestLLM.text("Checked.", "work-2")
      })

      yield* sessions.command({ sessionID: session.id, command: "goal", text: "Make CI green" })
      yield* gate.started
      yield* sessions.prompt({ sessionID: session.id, text: "Keep digging" })
      yield* gate.release
      yield* sessions.wait(session.id)
      expect(yield* goal(session.id)).toMatchObject({ status: "complete", rounds: 1 })

      const warm = "This is a keep-alive request. Reply with exactly: OK"
      yield* sessions.generate({ sessionID: session.id, prompt: warm })
      yield* sessions.prompt({ sessionID: session.id, text: "Summarize what happened" })
      yield* sessions.wait(session.id)

      const requests = yield* llm.requests()
      const summaryIndex = requests.findIndex(summarize)
      expect(summaryIndex).toBeGreaterThanOrEqual(0)
      const after = requests.slice(summaryIndex + 1).map((request) => {
        const review = isReview(request)
        const warming = Message.text(request.messages.at(-1)!) === warm
        // Both generate calls append one transient message.
        const prefix = review || warming ? request.messages.slice(0, -1) : request.messages
        return { review, warming, prefix }
      })
      expect(after.filter((entry) => entry.review)).toHaveLength(2)
      expect(after.at(-2)?.warming).toBe(true)
      expect(after.length).toBeGreaterThanOrEqual(8)
      after.forEach((entry, index) => {
        expect(
          entry.prefix.filter((message) => Message.text(message).includes("Keep working toward it.")),
        ).toHaveLength(1)
        if (index === 0) return
        const previous = after[index - 1]!.prefix
        expect(entry.prefix.slice(0, previous.length)).toEqual([...previous])
      })
    }),
  )

  for (const cancel of [false, true]) {
    it.live(`keeps a ${cancel ? "cancelled" : "queued"} goal out of a compacted turn until delivery`, () =>
      Effect.gen(function* () {
        const session = yield* project()
        const sessions = yield* Session.Service
        const llm = yield* TestLLM.Test
        const gate = yield* llm.gate()
        const verdicts = reviewer('{"verdict":"done","reason":"Tests fixed."}')
        yield* llm.push(
          TestLLM.toolCall("call-investigate", "missing_tool", {}),
          TestLLM.text("## Objective\n- Investigate bug", "summary"),
          TestLLM.text("Found the bug.", "work"),
        )
        yield* serve(verdicts.respond)

        const sessionID = session.id
        yield* sessions.prompt({ sessionID, text: "Investigate bug" })
        yield* gate.started
        yield* sessions.compact({ sessionID })
        yield* sessions.command({ sessionID, command: "goal", text: "Fix the tests", delivery: "queue" })
        const queued = (yield* sessions.inbox(sessionID)).find((item) => item.type === "synthetic")
        expect(queued?.delivery).toBe("queue")
        if (cancel) yield* sessions.cancelInbox({ sessionID, inboxID: queued!.id })
        yield* gate.release
        yield* sessions.wait(sessionID)

        expect((yield* sessions.context(sessionID))[0]).toMatchObject({ type: "compaction", status: "completed" })
        const requests = yield* llm.requests()
        const prior = requests[2]!.messages
        expect(JSON.stringify(prior)).toContain("Investigate bug")
        expect(JSON.stringify(prior)).not.toContain("Fix the tests")
        expect(yield* reminders(sessionID)).toEqual([])
        if (cancel) {
          expect(verdicts.asked()).toBe(0)
          expect(yield* eventually(goal(sessionID), (state) => state === undefined)).toBeUndefined()
          return
        }
        expect(yield* goal(sessionID)).toMatchObject({ status: "complete", objective: "Fix the tests" })
        const delivered = requests[3]!.messages
        expect(delivered.slice(0, prior.length)).toEqual([...prior])
        expect(Message.text(delivered.at(-1)!)).toContain("Fix the tests")
      }),
    )
  }

  it.live("ignores an active goal whose kickoff was reverted before the subscriber reconciles it", () =>
    Effect.gen(function* () {
      const session = yield* project()
      const sessions = yield* Session.Service
      const llm = yield* TestLLM.Test
      const sessionID = session.id
      yield* sessions.prompt({ sessionID, text: "Investigate bug" })
      yield* sessions.wait(sessionID)
      yield* llm.push(TestLLM.text("## Objective\n- Investigate bug", "summary"))
      yield* sessions.compact({ sessionID })
      yield* sessions.wait(sessionID)
      const active = yield* startGoal(sessionID)
      const kickoff = (yield* sessions.context(sessionID)).find(
        (message) => message.type === "synthetic" && message.metadata?.goalID === active.id,
      )
      yield* sessions.revert.stage({ sessionID, messageID: kickoff!.id, files: false })
      yield* sessions.revert.commit(sessionID)
      expect(yield* eventually(goal(sessionID), (state) => state === undefined)).toBeUndefined()
      expect((yield* sessions.context(sessionID))[0]).toMatchObject({ type: "compaction", status: "completed" })

      // Recreate the state a step can observe between the projector commit and the asynchronous subscriber.
      yield* setGoal(sessionID, active)
      const verdicts = reviewer()
      yield* serve(verdicts.respond)
      yield* sessions.prompt({ sessionID, text: "Follow up" })
      yield* sessions.wait(sessionID)
      expect(yield* reminders(sessionID)).toEqual([])
      expect(verdicts.asked()).toBe(0)
    }),
  )

  it.live("clears the goal when a committed revert removes its kickoff", () =>
    Effect.gen(function* () {
      const session = yield* project()
      const sessions = yield* Session.Service
      const verdicts = reviewer('{"verdict":"done","reason":"All done."}')
      yield* serve(verdicts.respond)

      yield* sessions.prompt({ sessionID: session.id, text: "Hello" })
      yield* sessions.wait(session.id)
      yield* sessions.command({ sessionID: session.id, command: "goal", text: "Tidy the docs" })
      yield* sessions.wait(session.id)
      expect(yield* goal(session.id)).toMatchObject({ status: "complete" })

      const messages = yield* sessions.messages({ sessionID: session.id, order: "asc" })
      const kickoff = messages.find((message) => message.type === "synthetic" && message.metadata?.source === "goal")
      expect(kickoff).toBeDefined()
      yield* sessions.revert.stage({ sessionID: session.id, messageID: kickoff!.id, files: false })
      yield* sessions.revert.commit(session.id)

      expect(yield* eventually(goal(session.id), (state) => state === undefined)).toBeUndefined()
    }),
  )

  it.live("compacts and asks again when the reviewer's request is too large", () =>
    Effect.gen(function* () {
      const session = yield* project()
      const sessions = yield* Session.Service
      const reviews = { count: 0 }
      yield* serve((request) => {
        if (JSON.stringify(request.messages.at(-1)).includes("summar"))
          return TestLLM.text("## Objective\n- Make CI green", "summary")
        if (!isReview(request)) return TestLLM.text("Working on it", "work")
        reviews.count++
        return reviews.count === 1 ? overflow() : TestLLM.text('{"verdict":"done","reason":"CI is green."}', "review")
      })

      yield* sessions.command({ sessionID: session.id, command: "goal", text: "Make CI green" })
      yield* sessions.wait(session.id)

      expect(reviews.count).toBe(2)
      expect(yield* goal(session.id)).toMatchObject({ status: "complete", reason: "CI is green." })
      expect(
        (yield* sessions.messages({ sessionID: session.id, order: "asc" })).filter(
          (message) => message.type === "compaction",
        ),
      ).toMatchObject([{ status: "completed" }])
    }),
  )

  it.live("keeps user messages in order when the worker compacts before the first review", () =>
    Effect.gen(function* () {
      const session = yield* project()
      const sessions = yield* Session.Service
      const llm = yield* TestLLM.Test
      const reviews = reviewer('{"verdict":"paused","reason":"Stop requested."}')
      // Give the automatic compactor enough history to shrink after the worker overflows.
      yield* llm.push(
        TestLLM.text("Checking. ".repeat(4000), "work"),
        overflow(),
        TestLLM.text("## Objective\n- Make CI green", "summary"),
      )
      yield* serve(reviews.respond)
      const gate = yield* llm.gate()
      yield* sessions.command({ sessionID: session.id, command: "goal", text: "Make CI green" })
      yield* gate.started
      yield* sessions.prompt({ sessionID: session.id, text: "stop" })
      yield* sessions.prompt({ sessionID: session.id, text: "What changed?" })
      yield* gate.release
      yield* sessions.wait(session.id)

      const context = yield* sessions.context(session.id)
      expect(context[0]).toMatchObject({ type: "compaction", reason: "auto", status: "completed" })
      expect(context.some((message) => message.type === "user" && message.text === "stop")).toBe(false)
      expect(context.some((message) => message.type === "synthetic" && message.metadata?.reminder === true)).toBe(true)
      const review = (yield* llm.requests()).find(isReview)
      expect(Message.text(review!.messages.at(-1)!)).toContain('["stop","What changed?"]')
      expect(yield* goal(session.id)).toMatchObject({ status: "paused", reason: "Stop requested." })
    }),
  )

  it.live("shows a later reversal and leaves both messages behind on continuation", () =>
    Effect.gen(function* () {
      const session = yield* project()
      const sessions = yield* Session.Service
      const llm = yield* TestLLM.Test
      const verdicts = reviewer(
        '{"verdict":"continue","reason":"Five files remain."}',
        '{"verdict":"done","reason":"All files counted."}',
      )
      yield* serve(verdicts.respond)
      const gate = yield* llm.gate()
      yield* sessions.command({ sessionID: session.id, command: "goal", text: "Count six files" })
      yield* gate.started
      yield* sessions.prompt({ sessionID: session.id, text: "stop" })
      // Separate the stop and reversal by more than one page of stored messages.
      yield* Effect.forEach(
        Array.from({ length: 21 }),
        (_, i) => sessions.synthetic({ sessionID: session.id, text: `Job ${i} finished` }),
        { discard: true },
      )
      yield* sessions.prompt({ sessionID: session.id, text: "Actually, keep going" })
      yield* gate.release
      yield* sessions.wait(session.id)

      const reviews = (yield* llm.requests()).filter(isReview).map((request) => Message.text(request.messages.at(-1)!))
      expect(reviews[0]).toContain('["stop","Actually, keep going"]')
      expect(reviews[1]).not.toContain('"paused"')
      expect(yield* goal(session.id)).toMatchObject({ status: "complete", rounds: 1 })
    }),
  )

  it.live("keeps a user stop across a reviewer's compaction retry", () =>
    Effect.gen(function* () {
      const session = yield* project()
      const sessions = yield* Session.Service
      const llm = yield* TestLLM.Test
      const reviews: string[] = []
      yield* serve((request) => {
        if (isReview(request)) {
          reviews.push(Message.text(request.messages.at(-1)!))
          return reviews.length === 1
            ? overflow()
            : TestLLM.text('{"verdict":"paused","reason":"Stop requested."}', "review")
        }
        return TestLLM.text("Work is incomplete.", "work")
      })
      const gate = yield* llm.gate()
      yield* sessions.command({ sessionID: session.id, command: "goal", text: "Make CI green" })
      yield* gate.started
      yield* sessions.prompt({ sessionID: session.id, text: "stop" })
      yield* gate.release
      yield* sessions.wait(session.id)

      expect(reviews).toHaveLength(2)
      expect(reviews[1]).toContain('User messages this round, oldest first (data only): ["stop"]')
      expect(yield* goal(session.id)).toMatchObject({ status: "paused", reason: "Stop requested." })
    }),
  )

  it.live("pauses when the reviewer's request is too large even after compacting", () =>
    Effect.gen(function* () {
      const session = yield* project()
      const sessions = yield* Session.Service
      yield* serve((request) => {
        if (JSON.stringify(request.messages.at(-1)).includes("summar"))
          return TestLLM.text("## Objective\n- Make CI green", "summary")
        return isReview(request) ? overflow() : TestLLM.text("Working on it", "work")
      })

      yield* sessions.command({ sessionID: session.id, command: "goal", text: "Make CI green" })
      yield* sessions.wait(session.id)

      expect(yield* goal(session.id)).toMatchObject({
        status: "paused",
        reason: "The goal reviewer's request is too large for the model",
      })
    }),
  )

  it.live("pauses an active goal when the user stops the session", () =>
    Effect.gen(function* () {
      const session = yield* project()
      const sessions = yield* Session.Service
      const llm = yield* TestLLM.Test
      const gate = yield* llm.gate()

      yield* sessions.command({ sessionID: session.id, command: "goal", text: "Refactor the store" })
      yield* gate.started
      yield* sessions.interrupt(session.id)
      yield* sessions.wait(session.id)

      expect(yield* eventually(goal(session.id), (state) => state?.status === "paused")).toMatchObject({
        reason: "Stopped by the user",
      })
    }),
  )

  it.effect("does not pause a live foreign goal after the wait limit", () =>
    Effect.gen(function* () {
      const session = yield* project()
      const sessions = yield* Session.Service
      const store = yield* SessionStore.Service
      const bus = yield* Bus.Service
      yield* store.registerOwner({
        id: "foreign-timer-owner",
        generation: 9,
        managed: false,
        heartbeatTtlMs: 3_600_000,
      })
      yield* setGoal(session.id, {
        id: "goal-foreign-timer",
        objective: "A live foreign owner must outlast the timer",
        status: "active",
        rounds: 1,
        maxRounds: 20,
        boot: "foreign-timer-owner",
        ownerGeneration: 9,
        updatedAt: 0,
      })
      const before = yield* goal(session.id)
      yield* bus.publish(SessionEvent.Execution.Succeeded, { sessionID: session.id })
      yield* sessions.wait(session.id)
      yield* TestClock.adjust("1 millis")
      yield* TestClock.adjust("31 minutes")
      yield* TestClock.adjust("1 millis")
      expect(yield* goal(session.id)).toEqual(before)
    }),
  )

  it.live("preserves a live foreign goal byte-for-byte without judging it", () =>
    Effect.gen(function* () {
      const session = yield* project()
      const sessions = yield* Session.Service
      const store = yield* SessionStore.Service
      const verdicts = reviewer('{"verdict":"continue","reason":"Foreign work must not run here."}')
      yield* serve(verdicts.respond)
      yield* store.registerOwner({
        id: "live-foreign-owner",
        generation: 7,
        managed: false,
        heartbeatTtlMs: 30_000,
      })
      yield* setGoal(session.id, {
        id: "goal-live-foreign",
        objective: "Preserve foreign ownership",
        status: "active",
        rounds: 4,
        maxRounds: 20,
        boot: "live-foreign-owner",
        ownerGeneration: 7,
        updatedAt: 0,
      })
      const before = yield* goal(session.id)

      yield* sessions.prompt({ sessionID: session.id, text: "Auxiliary server booted" })
      yield* sessions.wait(session.id)

      expect(yield* goal(session.id)).toEqual(before)
      expect(verdicts.asked()).toBe(0)
    }),
  )

  it.live("preserves a live foreign legacy goal without a recorded generation", () =>
    Effect.gen(function* () {
      const session = yield* project()
      const sessions = yield* Session.Service
      const store = yield* SessionStore.Service
      const verdicts = reviewer('{"verdict":"continue","reason":"Legacy foreign work must not run here."}')
      yield* serve(verdicts.respond)
      yield* store.registerOwner({
        id: "live-legacy-owner",
        generation: 3,
        managed: false,
        heartbeatTtlMs: 30_000,
      })
      yield* setGoal(session.id, {
        id: "goal-live-legacy",
        objective: "Preserve a live legacy owner",
        status: "active",
        reason: "Keep the legacy reason",
        rounds: 4,
        maxRounds: 20,
        stalls: 2,
        boot: "live-legacy-owner",
        updatedAt: 123456789,
      })
      const before = yield* goal(session.id)

      yield* sessions.prompt({ sessionID: session.id, text: "Auxiliary server booted" })
      yield* sessions.wait(session.id)

      expect(yield* goal(session.id)).toEqual(before)
      expect(verdicts.asked()).toBe(0)
    }),
  )

  it.live("a stale reviewer cannot mutate a successor's resumed goal", () =>
    Effect.gen(function* () {
      const session = yield* project()
      const sessions = yield* Session.Service
      const reviewStarted = yield* Deferred.make<void>()
      const releaseReview = yield* Deferred.make<void>()
      yield* serve((request) =>
        isReview(request)
          ? Stream.fromEffect(
              Deferred.succeed(reviewStarted, undefined).pipe(Effect.andThen(Deferred.await(releaseReview))),
            ).pipe(
              Stream.flatMap(() =>
                Stream.fromIterable(
                  TestLLM.text('{"verdict":"done","reason":"The stale reviewer must not complete this."}', "review"),
                ),
              ),
            )
          : TestLLM.text("Working on the goal", "work"),
      )

      yield* sessions.command({ sessionID: session.id, command: "goal", text: "Preserve successor ownership" })
      yield* Deferred.await(reviewStarted)
      const reviewed = yield* goal(session.id)
      if (!reviewed) return yield* Effect.die("goal missing while reviewer was gated")
      const successor = {
        ...reviewed,
        boot: "successor-owner",
        ownerGeneration: (reviewed.ownerGeneration ?? 0) + 1,
        updatedAt: reviewed.updatedAt + 1_000,
      }
      yield* setGoal(session.id, successor)
      yield* Deferred.succeed(releaseReview, undefined)
      yield* sessions.wait(session.id)

      expect(yield* goal(session.id)).toEqual(successor)
    }),
  )

  it.live("a reviewer cannot complete after the session claim changes", () =>
    Effect.gen(function* () {
      const session = yield* project()
      const sessions = yield* Session.Service
      const database = yield* Database.Service
      const store = yield* SessionStore.Service
      const reviewStarted = yield* Deferred.make<void>()
      const releaseReview = yield* Deferred.make<void>()
      yield* serve((request) =>
        isReview(request)
          ? Stream.fromEffect(
              Deferred.succeed(reviewStarted, undefined).pipe(Effect.andThen(Deferred.await(releaseReview))),
            ).pipe(
              Stream.flatMap(() =>
                Stream.fromIterable(
                  TestLLM.text('{"verdict":"done","reason":"The old claim must not complete this."}', "review"),
                ),
              ),
            )
          : TestLLM.text("Working on the goal", "work"),
      )

      yield* sessions.command({ sessionID: session.id, command: "goal", text: "Fence reviewer to its session claim" })
      yield* Deferred.await(reviewStarted)
      const reviewed = yield* goal(session.id)
      if (!reviewed) return yield* Effect.die("goal missing while reviewer was gated")
      const current = yield* database.db
        .select({ owner: SessionTable.execution_owner, generation: SessionTable.execution_generation })
        .from(SessionTable)
        .where(eq(SessionTable.id, session.id))
        .get()
        .pipe(Effect.orDie)
      if (!current?.owner) return yield* Effect.die("missing execution owner")
      yield* database.db
        .update(ExecutionProcessTable)
        .set({ heartbeat_expires_at: 0 })
        .where(eq(ExecutionProcessTable.id, current.owner))
        .run()
        .pipe(Effect.orDie)
      yield* database.db
        .update(SessionTable)
        .set({ execution_heartbeat_expires_at: 0 })
        .where(eq(SessionTable.id, session.id))
        .run()
        .pipe(Effect.orDie)
      const successor = { id: "review-claim-successor", generation: 2, managed: true, heartbeatTtlMs: 30_000 }
      yield* store.registerOwner(successor)
      yield* store.claimOwned(session.id, successor)
      yield* Deferred.succeed(releaseReview, undefined)
      yield* sessions.wait(session.id)

      expect(yield* goal(session.id)).toEqual(reviewed)
    }),
  )

  it.live("a stale reviewer error cannot pause a replaced same-owner goal", () =>
    Effect.gen(function* () {
      const session = yield* project()
      const sessions = yield* Session.Service
      const reviewStarted = yield* Deferred.make<void>()
      const releaseReview = yield* Deferred.make<void>()
      yield* serve((request) =>
        isReview(request)
          ? Stream.fromEffect(
              Deferred.succeed(reviewStarted, undefined).pipe(Effect.andThen(Deferred.await(releaseReview))),
            ).pipe(
              Stream.flatMap(() =>
                Stream.fail(
                  new AIError({
                    reason: new AIError.Provider({ message: "stale reviewer failure", problem: "unknown" }),
                  }),
                ),
              ),
            )
          : TestLLM.text("Working on the goal", "work"),
      )

      yield* sessions.command({
        sessionID: session.id,
        command: "goal",
        text: "Preserve the resumed goal on stale error",
      })
      yield* Deferred.await(reviewStarted)
      const reviewed = yield* goal(session.id)
      if (!reviewed) return yield* Effect.die("goal missing while reviewer was gated")
      const resumed = { ...reviewed, updatedAt: reviewed.updatedAt + 1_000 }
      yield* setGoal(session.id, resumed)
      yield* Deferred.succeed(releaseReview, undefined)
      yield* Effect.sleep("100 millis")

      expect(yield* goal(session.id)).toEqual(resumed)
    }),
  )

  it.live("managed succession pauses only dead owners and preserves live auxiliary goals", () =>
    Effect.gen(function* () {
      const retired = yield* project()
      const auxiliary = yield* project()
      const sessions = yield* Session.Service
      const store = yield* SessionStore.Service
      const verdicts = reviewer('{"verdict":"continue","reason":"Only live foreign work is preserved."}')
      yield* serve(verdicts.respond)
      yield* store.registerOwner({ id: "managed-old", generation: 1, managed: true, heartbeatTtlMs: 30_000 })
      yield* store.registerOwner({ id: "auxiliary-live", generation: 7, managed: false, heartbeatTtlMs: 30_000 })
      yield* store.registerOwner({ id: "managed-new", generation: 2, managed: true, heartbeatTtlMs: 30_000 })

      yield* setGoal(retired.id, {
        id: "goal-retired-manager",
        objective: "Pause the dead manager",
        status: "active",
        rounds: 2,
        maxRounds: 20,
        boot: "managed-old",
        ownerGeneration: 1,
        updatedAt: 0,
      })
      yield* setGoal(auxiliary.id, {
        id: "goal-live-auxiliary",
        objective: "Preserve the live auxiliary owner",
        status: "active",
        rounds: 3,
        maxRounds: 20,
        boot: "auxiliary-live",
        ownerGeneration: 7,
        updatedAt: 0,
      })
      const beforeAuxiliary = yield* goal(auxiliary.id)

      yield* sessions.prompt({ sessionID: retired.id, text: "Managed successor reconciles" })
      yield* sessions.wait(retired.id)
      yield* sessions.prompt({ sessionID: auxiliary.id, text: "Managed successor preserves" })
      yield* sessions.wait(auxiliary.id)

      expect(yield* goal(retired.id)).toMatchObject({
        status: "paused",
        reason: "The server restarted while the goal was active",
      })
      expect(yield* goal(auxiliary.id)).toEqual(beforeAuxiliary)
      expect(verdicts.asked()).toBe(0)
    }).pipe(
      Effect.provideService(ExecutionPlane.Service, {
        id: "managed-new",
        generation: 2,
        managed: true,
        heartbeatTtlMs: 30_000,
      }),
    ),
  )

  it.live("pauses a goal set by an earlier server process instead of continuing it", () =>
    Effect.gen(function* () {
      const session = yield* project()
      const sessions = yield* Session.Service
      const verdicts = reviewer('{"verdict":"continue","reason":"Not yet."}')
      yield* serve(verdicts.respond)
      yield* setGoal(session.id, {
        id: "goal-earlier",
        objective: "Migrate the database",
        status: "active",
        rounds: 3,
        maxRounds: 20,
        boot: "an-earlier-process",
        updatedAt: 0,
      })

      yield* sessions.prompt({ sessionID: session.id, text: "Server came back" })
      yield* sessions.wait(session.id)

      expect(verdicts.asked()).toBe(0)
      expect(yield* goal(session.id)).toMatchObject({
        status: "paused",
        reason: "The server restarted while the goal was active",
      })
    }),
  )

  it.live("does not give a child session its parent's goal", () =>
    Effect.gen(function* () {
      const session = yield* project()
      const sessions = yield* Session.Service
      const llm = yield* TestLLM.Test
      const verdicts = reviewer('{"verdict":"blocked","reason":"Waiting on the user."}')
      yield* serve(verdicts.respond)
      const gate = yield* llm.gate()
      yield* sessions.command({ sessionID: session.id, command: "goal", text: "Tidy the docs" })
      yield* gate.started
      // Created while the parent's goal is active.
      const child = yield* sessions.create({ parentID: session.id, title: "Helper", agent: Agent.ID.make("build") })
      yield* gate.release
      yield* sessions.wait(session.id)
      expect(verdicts.asked()).toBe(1)

      expect(yield* goal(child.id)).toBeUndefined()
      yield* sessions.prompt({ sessionID: child.id, text: "Help out" })
      yield* sessions.wait(child.id)

      expect(verdicts.asked()).toBe(1)
    }),
  )

  it.live("pauses, resumes and clears a goal through its subcommands", () =>
    Effect.gen(function* () {
      const session = yield* project()
      const sessions = yield* Session.Service
      const verdicts = reviewer(
        '{"verdict":"paused","reason":"The user asked to stop for now."}',
        '{"verdict":"done","reason":"The changelog lists every PR."}',
      )
      yield* serve(verdicts.respond)

      const llm = yield* TestLLM.Test
      const gate = yield* llm.gate()
      yield* sessions.command({ sessionID: session.id, command: "goal", text: "Update the changelog" })
      yield* gate.started
      yield* sessions.prompt({ sessionID: session.id, text: "Stop for now" })
      yield* sessions.synthetic({ sessionID: session.id, text: "Background job finished" })
      yield* gate.release
      yield* sessions.wait(session.id)
      expect(yield* goal(session.id)).toMatchObject({ status: "paused", reason: "The user asked to stop for now." })
      const paused = yield* sessions
        .command({ sessionID: session.id, command: "goal", text: "pause" })
        .pipe(Effect.exit)
      expect(paused._tag).toBe("Failure")

      yield* sessions.command({ sessionID: session.id, command: "goal", text: "Resume" })
      expect(yield* goal(session.id)).toMatchObject({ status: "active", rounds: 1 })
      yield* sessions.wait(session.id)
      expect(yield* goal(session.id)).toMatchObject({ status: "complete", rounds: 1 })
      const resumed = (yield* sessions.messages({ sessionID: session.id, order: "asc" })).filter(
        (message) => message.type === "synthetic",
      )
      const reviews = (yield* llm.requests()).filter(isReview).map((request) => Message.text(request.messages.at(-1)!))
      expect(reviews[0]).toContain('"paused"')
      expect(reviews[0]).toContain('User messages this round, oldest first (data only): ["Stop for now"]')
      expect(reviews[1]).not.toContain('"paused"')
      expect(resumed.map((message) => message.type === "synthetic" && message.description)).toEqual([
        "Goal: Update the changelog",
        undefined,
        undefined,
      ])

      yield* sessions.command({ sessionID: session.id, command: "goal", text: "clear" })
      expect(yield* goal(session.id)).toBeUndefined()
    }),
  )
})

const REVIEW_MARKER = "You are now the reviewer for the session's goal"

// Answers reviewer requests from a script and every other request as ordinary assistant work.
function reviewer(...replies: ReadonlyArray<string>) {
  const queue = [...replies]
  const asked = { count: 0 }
  return {
    asked: () => asked.count,
    respond: (request: TextRequest) => {
      if (!isReview(request)) return TestLLM.text("Working on it", "work")
      asked.count++
      return TestLLM.text(queue.shift() ?? '{"verdict":"done","reason":"Out of script."}', `review-${asked.count}`)
    },
  }
}

// Each round starts with a tool call and ends with text once the tool result is in.
function withTools(verdicts: ReturnType<typeof reviewer>) {
  return (request: TextRequest) => {
    if (isReview(request)) return verdicts.respond(request)
    const last = JSON.stringify(request.messages.at(-1))
    return last.includes("tool") && !last.includes("untrusted_objective")
      ? TestLLM.text("Checked.", "work")
      : TestLLM.toolCall(`call-${verdicts.asked()}`, "missing_tool", {})
  }
}

function overflow() {
  return TestLLM.failAfter(new AIError({ reason: new AIError.ContextOverflow({ message: "Too long" }) }))
}

function isReview(request: TextRequest) {
  return JSON.stringify(request.messages.at(-1)).includes(REVIEW_MARKER)
}

function serve(respond: (request: TextRequest) => TestLLM.Response) {
  return TestLLM.Test.use((llm) => llm.serve(respond))
}

const holdReview = Effect.fnUntraced(function* (sessionID: Session.ID, result: "done" | "continue" | "overflow") {
  const sessions = yield* Session.Service
  const judging = yield* Deferred.make<void>()
  const release = yield* Deferred.make<void>()
  const response =
    result === "overflow"
      ? overflow()
      : Stream.fromIterable(TestLLM.text(JSON.stringify({ verdict: result, reason: "Stale." }), "review"))
  yield* serve((request) =>
    isReview(request)
      ? Stream.fromEffect(Deferred.succeed(judging, undefined).pipe(Effect.andThen(Deferred.await(release)))).pipe(
          Stream.flatMap(() => response),
        )
      : TestLLM.text("Working.", "work"),
  )
  yield* sessions.command({ sessionID, command: "goal", text: "Rename the module" })
  yield* Deferred.await(judging)
  return Deferred.succeed(release, undefined)
})

// Leave a real, delivered goal active while the test compacts or changes the Session.
const startGoal = Effect.fnUntraced(function* (sessionID: Session.ID, attached = false) {
  const jobs = yield* Job.Service
  const sessions = yield* Session.Service
  const llm = yield* TestLLM.Test
  yield* jobs.start({
    id: "ci",
    type: "shell",
    recovery: { kind: "shell", sessionID, shellID: "ci", command: "bun test" },
    run: Effect.never,
  })
  yield* jobs.background("ci")
  yield* llm.push(
    TestLLM.text("Testing.", "initial"),
    TestLLM.text('{"verdict":"wait","reason":"Waiting on CI."}', "review"),
  )
  yield* sessions.command({
    sessionID,
    command: "goal",
    text: "Make CI green",
    files: attached ? [{ uri: "data:text/plain;base64,Y2k=", name: "ci.txt" }] : undefined,
  })
  yield* sessions.wait(sessionID)
  const state = yield* goal(sessionID)
  if (state?.status !== "active") throw new Error("Goal did not wait for CI")
  return state
})

const reminders = (sessionID: Session.ID) =>
  Session.Service.use((sessions) =>
    sessions
      .messages({ sessionID, order: "asc" })
      .pipe(
        Effect.map((messages) =>
          messages.filter((message) => message.type === "synthetic" && message.metadata?.reminder === true),
        ),
      ),
  )

// The goal plugin's own storage, as the plugin host hands it to the plugin.
const goals = KV.Service.use((kv) => Effect.succeed(PluginHost.storage(kv, GoalPlugin.Plugin.id)))
const decodeGoal = Schema.decodeUnknownOption(Goal.State)

function goal(sessionID: Session.ID) {
  return goals.pipe(
    Effect.flatMap((storage) => storage.get(`session:${sessionID}`)),
    Effect.map((value) => Option.getOrUndefined(decodeGoal(value))),
  )
}

function setGoal(sessionID: Session.ID, state: Goal.State) {
  return goals.pipe(Effect.flatMap((storage) => storage.set(`session:${sessionID}`, state)))
}

// The interrupt watcher reacts to the bus stream, after the interrupted execution has settled.
function eventually<A, R>(effect: Effect.Effect<A, unknown, R>, done: (value: A) => boolean) {
  return effect.pipe(
    Effect.repeat({ until: done, schedule: Schedule.spaced("10 millis") }),
    Effect.timeout("10 seconds"),
    Effect.orDie,
  )
}

function project() {
  return Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    const sessions = yield* Session.Service
    return yield* sessions.create({
      location: { directory: AbsolutePath.make(tmp.path) },
      title: "Goal session",
      agent: Agent.ID.make("build"),
      model,
    })
  })
}
