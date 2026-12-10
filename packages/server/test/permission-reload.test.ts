import { expect } from "bun:test"
import fs from "node:fs/promises"
import path from "node:path"
import { Session } from "@opencode/schema/session"
import { Effect, Schema } from "effect"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { ServerFetch } from "../src/fetch"

const SessionResponse = Schema.Struct({ data: Schema.toEncoded(Session.Info) })
const AskResponse = Schema.Struct({ data: Schema.Struct({ id: Schema.String, effect: Schema.String }) })

it.live("keeps configured permission denies right after a location reload", () =>
  Effect.gen(function* () {
    const dir = yield* tmpdirScoped("opencode-permission-reload-")
    yield* Effect.promise(() =>
      fs.writeFile(
        path.join(dir.path, "opencode.json"),
        JSON.stringify({
          permissions: [
            { action: "shell", resource: "*", effect: "allow" },
            { action: "shell", resource: "curl *", effect: "deny" },
          ],
        }),
      ),
    )
    const handler = yield* ServerFetch.make({
      app: { version: "test" },
      database: { path: ":memory:" },
      fs: { filewatcher: false },
      models: { fetch: false },
    })
    const request = (url: string, body: unknown) =>
      Effect.promise(async () => {
        const response = await handler(
          new Request(`http://opencode.local${url}`, {
            method: "POST",
            headers: { "content-type": "application/json" },
            body: JSON.stringify(body),
          }),
        )
        return { status: response.status, body: response.status === 204 ? undefined : await response.json() }
      })
    const session = Schema.decodeUnknownSync(SessionResponse)(
      (yield* request("/api/session", { location: { directory: dir.path } })).body,
    )
    const check = Effect.fnUntraced(function* (command: string) {
      const result = yield* request(`/api/session/${session.data.id}/permission`, {
        action: "shell",
        resources: [command],
      })
      expect(result.status).toBe(200)
      return Schema.decodeUnknownSync(AskResponse)(result.body).data.effect
    })

    // Settle the cold boot first, so the checks below exercise the reload alone.
    for (let attempt = 0; attempt < 100; attempt++) {
      if ((yield* check("ls")) === "allow" && (yield* check("curl x")) === "deny") break
      yield* Effect.sleep("50 millis")
    }
    expect(yield* check("curl x")).toBe("deny")
    expect(yield* check("ls")).toBe("allow")

    expect((yield* request("/api/location/reload", {})).status).toBeLessThan(300)
    // The reloaded Location activates its plugins asynchronously; a check right away must still deny.
    expect(yield* check("curl x")).toBe("deny")
    expect(yield* check("ls")).toBe("allow")
  }).pipe(Effect.scoped),
)
