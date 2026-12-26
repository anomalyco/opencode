import { expect } from "bun:test"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { PluginPromise } from "@opencode/core/plugin/promise"
import { Session } from "@opencode/core/session"
import { SessionErrors } from "@opencode/core/session/error"
import { SessionSchema } from "@opencode/core/session/schema"
import { Effect } from "effect"
import { testEffect } from "../lib/effect"
import { PluginTestLayer } from "./fixture"

const it = testEffect(PluginTestLayer)

it.live("Session errors expose diagnostic messages in plugin synthetic flow", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const context = yield* PluginHost.make(plugins, "test")
    const sessions = yield* Session.Service
    const missingSessionID = SessionSchema.ID.create()
    const missing = new SessionErrors.NotFoundError({ sessionID: missingSessionID })
    expect(missing.message).toBe(`Session not found: ${missingSessionID}`)
    const first = yield* context.session.create({ title: "First session" })
    const second = yield* context.session.create({ title: "Second session" })

    yield* PluginPromise.fromPromise({
      id: "test.session-synthetic.conflict",
      async setup(ctx) {
        const input = await ctx.session.synthetic({ sessionID: first.id, text: "Completion", resume: false })

        const conflict = await ctx.session
          .synthetic({ sessionID: second.id, id: input.id, text: "Conflicting completion", resume: false })
          .catch((error: unknown) => error)
        expect(conflict).toBeInstanceOf(Error)
        if (!(conflict instanceof Error)) throw new Error("Expected a synthetic conflict")
        expect(conflict).toMatchObject({
          _tag: "Session.SyntheticConflictError",
          sessionID: second.id,
          inputID: input.id,
        })
        expect(conflict.message).toBe(`Synthetic input ${input.id} conflicts for session ${second.id}`)
      },
    }).effect(context)
    expect(yield* sessions.inbox(first.id)).toHaveLength(1)
    expect(yield* sessions.inbox(second.id)).toEqual([])
  }),
)
