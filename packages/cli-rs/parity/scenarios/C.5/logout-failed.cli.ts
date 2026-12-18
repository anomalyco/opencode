import { defineCli } from "../../cli/run"
import type { Logged } from "../../lib/fake-server"
import { integrationRoutes, location, sink } from "./fixture"

const reads = (requests: Logged[], directory: string | RegExp) =>
  requests.filter((entry) => {
    const value = entry.query["location[directory]"]?.[0]
    if (entry.path !== "/api/plugin" || value === undefined) return false
    return typeof directory === "string" ? value.endsWith(directory) : directory.test(value)
  }).length

// `auth logout` when the server refuses: the spinner fails, then the message. The message counts the plugin reads
// before the removal: two, because the global config Location starts cold.
export default defineCli({
  args: ["auth", "logout", "openai", "cred_aaaaaaaa0001"],
  env: sink,
  server: {
    routes: [
      ...integrationRoutes(),
      {
        path: "/api/plugin",
        json: (entry: Logged, requests: Logged[]) => ({
          location,
          data:
            reads(requests, entry.query["location[directory]"]?.[0] ?? "") > 1
              ? [{ id: "opencode.core", source: { type: "builtin" }, features: {}, state: { status: "active" } }]
              : [],
        }),
      },
      {
        method: "DELETE",
        path: "/api/credential/:id",
        status: 400,
        json: (_: Logged, requests: Logged[]) => ({
          _tag: "BadRequest",
          message: `Credential is locked after ${reads(requests, /[/\\]opencode$/)} plugin reads`,
        }),
      },
    ],
  },
})
