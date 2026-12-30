import { expect, test } from "bun:test"
import { StreamEvent } from "@opencode/ai/effect"
import { Agent } from "@opencode/schema/agent"
import { Model } from "@opencode/schema/model"
import { Provider } from "@opencode/schema/provider"
import { Effect } from "effect"
import { Bus } from "@opencode/core/bus"
import { Session } from "@opencode/core/session"
import { SessionMessage } from "@opencode/core/session/message"
import { createStreamEventPublisher } from "@opencode/core/session/runner/publish-stream-event"
import { SessionStore } from "@opencode/core/session/store"

const sessionID = Session.ID.make("ses_publisher_ownership")
const assistantMessageID = SessionMessage.ID.make("msg_publisher_ownership")

function fixture() {
  const published: Array<{ readonly type: string; readonly data: unknown }> = []
  const publish: Bus.Interface["publish"] = (definition, data, options) =>
    Effect.gen(function* () {
      if (options?.commit) yield* options.commit(0)
      published.push({ type: definition.type, data })
      // SAFETY: the publisher ignores the returned payload; the mock records only type and data.
      return { type: definition.type, data } as never
    })
  let owned = true
  const assertOwned = Effect.suspend(() =>
    owned ? Effect.void : Effect.fail(new SessionStore.OwnerUnavailable({ sessionID, ownerID: "old-owner" })),
  )
  const publisher = createStreamEventPublisher(
    { publish },
    {
      sessionID,
      assistantMessageID,
      agent: Agent.ID.make("build"),
      model: Model.Ref.make({ id: Model.ID.make("model"), providerID: Provider.ID.make("provider") }),
      metadataKey: "test",
      started: 0,
      assertOwned,
    },
  )
  return {
    published,
    publisher,
    lose: () => {
      owned = false
    },
  }
}

function run<A, E>(effect: Effect.Effect<A, E, never>) {
  return Effect.runPromise(Effect.scoped(effect))
}

test("ownership loss suppresses buffered finalizer events", async () => {
  await run(
    Effect.gen(function* () {
      const state = yield* Effect.sync(fixture)
      yield* state.publisher.publish(StreamEvent.textStart({ id: "text" }))
      yield* state.publisher.publish(StreamEvent.textDelta({ id: "text", text: "leading owned text" }))
      yield* state.publisher.publish(StreamEvent.textDelta({ id: "text", text: "stale buffered text" }))
      state.lose()
      yield* state.publisher.flush().pipe(Effect.exit)
      expect(state.published.filter((event) => JSON.stringify(event.data).includes("stale buffered text"))).toEqual([])
      expect(state.published.filter((event) => event.type === "session.text.ended")).toEqual([])
    }),
  )
})

test("ownership loss suppresses a pending delta timer", async () => {
  await run(
    Effect.gen(function* () {
      const state = yield* Effect.sync(fixture)
      yield* state.publisher.publish(StreamEvent.textStart({ id: "text" }))
      yield* state.publisher.publish(StreamEvent.textDelta({ id: "text", text: "leading owned text" }))
      yield* state.publisher.publish(StreamEvent.textDelta({ id: "text", text: "stale timer text" }))
      state.lose()
      yield* Effect.sleep("150 millis")
      expect(state.published.filter((event) => JSON.stringify(event.data).includes("stale timer text"))).toEqual([])
    }),
  )
})

test("ownership loss suppresses tool progress and completion", async () => {
  await run(
    Effect.gen(function* () {
      const state = yield* Effect.sync(fixture)
      yield* state.publisher.publish(StreamEvent.toolCall({ id: "call", name: "shell", input: { command: "true" } }))
      state.lose()
      yield* state.publisher.progress("call", { status: "stale-progress" }).pipe(Effect.exit)
      yield* state.publisher
        .toolExecution("call", "shell", {
          content: [{ type: "text", text: "stale-completion" }],
        })
        .pipe(Effect.exit)
      const stale = state.published.filter(
        (event) =>
          event.type === "session.tool.progress" ||
          (event.type === "session.tool.success" && JSON.stringify(event.data).includes("stale-completion")),
      )
      expect(stale).toEqual([])
    }),
  )
})
