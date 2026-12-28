import { expect } from "bun:test"
import fs from "node:fs/promises"
import path from "node:path"
import { Session } from "@opencode/schema/session"
import { Effect, Schedule, Schema } from "effect"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { ServerFetch } from "../src/fetch"

const SessionResponse = Schema.Struct({ data: Schema.toEncoded(Session.Info) })
const AskResponse = Schema.Struct({ data: Schema.Struct({ id: Schema.String, effect: Schema.String }) })

it.live("keeps permission rules and plugin hooks fail-closed on boot and location reload", () =>
  Effect.gen(function* () {
    const dir = yield* tmpdirScoped("opencode-permission-reload-")
    const plugDir = path.join(dir.path, "plug")
    yield* Effect.promise(async () => {
      await fs.mkdir(plugDir, { recursive: true })
      await fs.writeFile(
        path.join(plugDir, "server.js"),
        `export default {
  id: "deny-demo",
  async setup(ctx) {
    await ctx.permission.hook("evaluate", async (event) => {
      if (event.action === "shell" && event.resources.some((resource) => resource.startsWith("whoami"))) {
        event.effect = "deny"
      }
    })
  },
}
`,
      )
      await fs.writeFile(
        path.join(dir.path, "opencode.json"),
        JSON.stringify({
          plugins: [plugDir],
          permissions: [
            { action: "shell", resource: "*", effect: "allow" },
            { action: "shell", resource: "curl *", effect: "deny" },
          ],
          policies: [{ action: "tool.use", resource: "shell:ssh *", effect: "deny" }],
        }),
      )
    })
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
    const verifyUntilReady = Effect.gen(function* () {
      yield* Effect.gen(function* () {
        expect(yield* check("ssh -V")).toBe("deny")
        expect(yield* check("curl x")).toBe("deny")
        expect(yield* check("whoami")).toBe("deny")
        return (yield* check("ls")) === "allow"
      }).pipe(
        Effect.filterOrFail((ready) => ready),
        Effect.retry(Schedule.spaced("10 millis")),
        Effect.timeout("10 seconds"),
      )
      expect(yield* check("ssh -V")).toBe("deny")
      expect(yield* check("curl x")).toBe("deny")
      expect(yield* check("whoami")).toBe("deny")
    })

    yield* verifyUntilReady

    for (let attempt = 0; attempt < 2; attempt++) {
      expect((yield* request("/api/location/reload", {})).status).toBeLessThan(300)
      yield* verifyUntilReady
    }
  }).pipe(Effect.scoped),
)
