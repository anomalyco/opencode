import { expect } from "bun:test"
import { Session } from "@opencode/core/session"
import { SessionExecution } from "@opencode/core/session/execution"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { Effect, Layer } from "effect"
import { it } from "../../core/test/lib/effect"
import { ServerFetch } from "../src/fetch"

it.live("session active reports only draining executions", () =>
  Effect.gen(function* () {
    const drainingID = Session.ID.make("ses_draining")
    const stoppingID = Session.ID.make("ses_stopping")
    const execution = Layer.succeed(
      SessionExecution.Service,
      SessionExecution.Service.of({
        active: Effect.succeed(new Set([drainingID, stoppingID])),
        draining: Effect.succeed(new Set([drainingID])),
        isActive: () => Effect.succeed(true),
        resume: () => Effect.void,
        wake: () => Effect.void,
        interrupt: () => Effect.succeed(false),
        awaitIdle: () => Effect.void,
      }),
    )
    const handler = yield* ServerFetch.make(
      {
        app: { version: "test-version" },
        config: { directory: process.cwd(), project: false },
        database: { path: ":memory:" },
        fs: { filewatcher: false },
        models: { fetch: false },
      },
      {
        overrides: [
          SessionExecution.node.replace(
            makeGlobalNode({ service: SessionExecution.Service, layer: execution, deps: [] }),
          ),
        ],
      },
    )
    const response = yield* Effect.promise(() => handler(new Request("http://opencode.local/api/session/active")))
    expect(response.status).toBe(200)
    expect(yield* Effect.promise(() => response.json())).toEqual({
      data: { [drainingID]: { type: "running" } },
    })
  }),
)
