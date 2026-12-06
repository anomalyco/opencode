import { expect } from "bun:test"
import { Session } from "@opencode/core/session"
import { Bus } from "@opencode/core/bus"
import { Flag } from "@opencode/core/flag"
import { SessionEvent } from "@opencode/core/session/event"
import { SessionRetry } from "@opencode/core/session/retry"
import { AbsolutePath } from "@opencode/schema/schema"
import { SessionMessage } from "@opencode/schema/session-message"
import { Context, Deferred, Effect, Fiber, Layer, Stream } from "effect"
import fs from "node:fs/promises"
import path from "node:path"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { serveRoutes } from "./fixture/routes"

for (const input of [
  { name: "dev default", channel: "dev", enabled: true },
  { name: "release default", channel: "latest", enabled: false },
  { name: "release opt-in", channel: "latest", overrides: "retry_now", enabled: true },
  { name: "dev opt-out", channel: "dev", overrides: "-retry_now", enabled: false },
  { name: "session project opt-in", channel: "latest", project: true, enabled: true },
  { name: "session project opt-out", channel: "dev", project: false, enabled: false },
])
  it.live(`retry-now respects ${input.name} without changing automatic retries`, () =>
    Effect.gen(function* () {
      const dir = yield* tmpdirScoped("opencode-session-retry-")
      const global = path.join(dir.path, "global")
      yield* Effect.promise(() => fs.mkdir(global))
      yield* Effect.promise(() =>
        Bun.write(
          path.join(dir.path, "opencode.json"),
          JSON.stringify(input.project === undefined ? {} : { experimental: { retry_now: input.project } }),
        ),
      )
      const ready = yield* Deferred.make<SessionRetry.Interface>()
      const server = yield* serveRoutes(
        {
          app: { version: "test", channel: input.channel },
          database: { path: ":memory:" },
          config: { directory: global, claude: false },
          fs: { filewatcher: false },
          models: { fetch: false },
        },
        [
          SessionRetry.node.replace(
            SessionRetry.node.mapLayer((layer) =>
              Layer.tap(layer, (context) => Deferred.succeed(ready, Context.get(context, SessionRetry.Service))),
            ),
          ),
        ],
      )
      const sessions = Context.get(server.context, Session.Service)
      const bus = Context.get(server.context, Bus.Service)
      const retries = yield* Deferred.await(ready)
      const session = yield* sessions.create({ location: { directory: AbsolutePath.make(dir.path) } })
      const post = (id: string, attempt: number) =>
        Effect.promise(() =>
          server.fetch(`http://opencode.local/api/experimental/session/${id}/retry`, {
            method: "POST",
            headers: { "content-type": "application/json", "x-opencode-directory": global },
            body: JSON.stringify({ assistantMessageID: "msg_retry", attempt }),
          }),
        )

      const flags = yield* Effect.promise(() =>
        server.fetch(`http://opencode.local/api/experimental/flag?location[directory]=${encodeURIComponent(dir.path)}`),
      )
      expect(flags.status).toBe(200)
      expect(yield* Effect.promise(() => flags.json())).toMatchObject({ data: { retry_now: input.enabled } })
      const target = {
        sessionID: session.id,
        assistantMessageID: SessionMessage.ID.make("msg_retry"),
        attempt: 2,
      }
      const scheduled = yield* bus
        .subscribe(SessionEvent.RetryScheduled)
        .pipe(Stream.take(1), Stream.runDrain, Effect.forkChild({ startImmediately: true }))
      const wait = yield* retries
        .wait({
          ...target,
          delay: 3_600_000,
          error: { type: "provider.transport", message: "Try later" },
        })
        .pipe(Effect.forkChild({ startImmediately: true }))
      yield* Fiber.join(scheduled)
      const response = yield* post(session.id, 2)
      if (input.enabled) {
        expect(response.status).toBe(200)
        expect(yield* Effect.promise(() => response.json())).toEqual({ retried: true })
        const duplicate = yield* post(session.id, 2)
        expect(duplicate.status).toBe(200)
        expect(yield* Effect.promise(() => duplicate.json())).toEqual({ retried: false })
      } else {
        expect(response.status).toBe(503)
        expect(yield* Effect.promise(() => response.json())).toMatchObject({
          message: expect.stringContaining("retry_now"),
        })
        expect(yield* retries.retry(target)).toBe(true)
      }
      yield* Fiber.join(wait)
      expect((yield* post("ses_missing", 2)).status).toBe(404)
      expect((yield* post(session.id, 0)).status).toBe(400)
    }).pipe(Effect.provideService(Flag.Overrides, input.overrides)),
  )
