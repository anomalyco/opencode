export * as AcpSessionHooks from "./session.js"

import type { Context } from "@opencode/plugin/effect/plugin"
import { Effect, Option, Stream } from "effect"
import { HiveHarness } from "../../../hive/harness.js"
import { AcpLanguageModel } from "./language-model.js"
import type { AcpSessions } from "./sessions.js"

const isAcp = (providerID: string) => providerID.startsWith(HiveHarness.prefix)

export const register = Effect.fn("AcpSessionHooks.register")(function* (ctx: Context, sessions: AcpSessions.Interface) {
  yield* ctx.session.hook("model.request", (event) =>
    Effect.sync(() => {
      if (!isAcp(event.model.providerID)) return
      event.headers[AcpLanguageModel.KIND_HEADER] = event.kind
      event.headers[AcpLanguageModel.SESSION_HEADER] = event.sessionID
      event.headers[AcpLanguageModel.AGENT_HEADER] = event.agent
    }),
  )
  // The harness retries what is worth retrying, and a replayed turn would repeat its tool calls.
  yield* ctx.session.hook("retry", (event) =>
    Effect.sync(() => {
      if (isAcp(event.model.providerID)) event.decision = { retry: false }
    }),
  )
  yield* ctx.event.subscribe({ types: ["session.deleted"] }).pipe(
    Stream.runForEach((event) => Effect.sync(() => sessions.remove(event.data.sessionID))),
    Effect.forkScoped({ startImmediately: true }),
  )
  // A finished subagent is rarely messaged again, so its harness stops without waiting for the idle timeout.
  yield* ctx.session.hook("experimental.idle", (event) =>
    Effect.gen(function* () {
      // Running children report back to this session, and the harness holds what it needs to answer them.
      sessions.hold(event.sessionID, event.background.length > 0)
      if (event.background.length > 0) return
      const session = yield* ctx.session.get({ sessionID: event.sessionID }).pipe(Effect.option)
      if (Option.isSome(session) && session.value.parentID) sessions.remove(event.sessionID)
    }),
  )
})
