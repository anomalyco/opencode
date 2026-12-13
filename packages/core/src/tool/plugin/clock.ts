export * as ClockTool from "./clock.js"

import type { Context } from "@opencode/plugin/effect/plugin"
import { SessionEvent } from "@opencode/schema/session-event"
import { Clock, Deferred, Effect, Schema, Stream } from "effect"
import { Bus } from "../../bus.js"
import { Persistent } from "../../plugin/provider/persistent.js"
import { Session } from "../../session.js"

export const Plugin = {
  id: "opencode.tool.clock",
  effect: Effect.fn("ClockTool.Plugin")(function* (ctx: Context) {
    const bus = yield* Bus.Service
    const sessions = yield* Session.Service
    yield* ctx.tool.transform((editor) => {
      editor.namespace({ name: "clock", description: "Read and wait on time." })
      editor.add({
        name: "curr_time",
        options: { namespace: "clock", codemode: false },
        description: "Return the current time in UTC.",
        input: Schema.Struct({}),
        output: Schema.String,
        execute: () => Clock.currentTimeMillis.pipe(Effect.map((now) => ({ output: `It is ${Persistent.utc(now)}.` }))),
      })
      editor.add({
        name: "sleep",
        options: { namespace: "clock", codemode: false },
        description:
          "Pause for the requested milliseconds. New input for the active turn interrupts sleep. Returns elapsed wall time.",
        input: Schema.Struct({ duration_ms: Schema.Int.check(Schema.isBetween({ minimum: 1, maximum: 43_200_000 })) }),
        output: Schema.String,
        execute: (input, context) =>
          Effect.scoped(
            Effect.gen(function* () {
              const start = yield* Clock.currentTimeMillis
              const wake = yield* Deferred.make<void>()
              const pending = sessions.inbox(context.sessionID).pipe(
                Effect.orDie,
                Effect.map((items) => items.some((item) => item.delivery === "steer")),
              )
              // Subscribe before the snapshot, including prompts promoted from queue to steer.
              yield* bus.subscribe([SessionEvent.InboxEnqueued, SessionEvent.InboxDeliveryChanged]).pipe(
                Stream.runForEach(
                  Effect.fnUntraced(function* (event) {
                    if (event.data.sessionID !== context.sessionID) return
                    const delivery =
                      event.type === SessionEvent.InboxEnqueued.type ? event.data.item.delivery : event.data.delivery
                    if (delivery === "steer" && (yield* pending)) yield* Deferred.succeed(wake, undefined)
                  }),
                ),
                Effect.forkScoped({ startImmediately: true }),
              )
              const interrupted =
                (yield* pending) ||
                (yield* Effect.raceFirst(
                  Deferred.await(wake).pipe(Effect.as(true)),
                  Effect.sleep(input.duration_ms).pipe(Effect.as(false)),
                ))
              const elapsed = ((yield* Clock.currentTimeMillis) - start) / 1000
              return {
                output: `Wall time: ${elapsed.toFixed(4)} seconds\n${interrupted ? "Sleep interrupted by new input." : "Sleep completed."}`,
              }
            }),
          ),
      })
    })
  }),
}
