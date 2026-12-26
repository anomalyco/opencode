import { expect } from "bun:test"
import { OpenCode } from "@opencode/client"
import { Effect } from "effect"
import { it } from "../../core/test/lib/effect"
import { ServerFetch } from "../src/fetch"

const setup = Effect.gen(function* () {
  const handler = yield* ServerFetch.make({
    app: { version: "test" },
    database: { path: ":memory:" },
    config: { project: false },
    models: { fetch: false },
    fs: { filewatcher: false },
  })
  const api = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: Object.assign((input: string | URL | Request, init?: RequestInit) => handler(new Request(input, init)), {
      preconnect: fetch.preconnect,
    }),
  })
  const session = yield* Effect.promise(async () => api.session.create({ title: "Agent switching" }))
  return { handler, sessionID: session.id }
})

it.live("rejects unknown and hidden agents at the HTTP boundary and accepts visible ones", () =>
  Effect.gen(function* () {
    const fixture = yield* setup
    const base = `http://opencode.local/api/session/${fixture.sessionID}`
    const post = (agent: string) =>
      fixture.handler(
        new Request(`${base}/agent`, {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({ agent }),
        }),
      )
    // The durable agent-switched messages record every accepted switch, and nothing else.
    const switchedAgents = async () => {
      const response = await fixture.handler(new Request(`${base}/message`))
      const body = (await response.json()) as { data: { type: string; agent?: string }[] }
      return body.data.filter((message) => message.type === "agent-switched").map((message) => message.agent)
    }
    yield* Effect.promise(async () => {
      // Plugins register built-in agents asynchronously; wait until the registry answers.
      for (let attempt = 0; attempt < 50; attempt++) {
        const probe = await fixture.handler(new Request("http://opencode.local/api/agent/plan"))
        if (probe.status === 200) break
        await new Promise((resolve) => setTimeout(resolve, 100))
      }

      const accepted = await post("plan")
      expect(accepted.status).toBe(204)

      const unknown = await post("missing-agent")
      expect(unknown.status).toBe(404)
      expect(await unknown.json()).toMatchObject({ _tag: "AgentNotFoundError", agentID: "missing-agent" })

      // The built-in title agent is hidden, so it is not selectable over the API.
      const hidden = await post("title")
      expect(hidden.status).toBe(400)
      expect(await hidden.json()).toMatchObject({ _tag: "InvalidRequestError", field: "agent" })

      // Rejected switches leave the session untouched.
      expect(await switchedAgents()).toEqual(["plan"])
    })
  }),
)
